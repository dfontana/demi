//! Bind a witnessed opening to the exact streamed final assistant message.
//! Pi's terminal manifest reports the messages produced in this run, not
//! prior session history. It accounts for intervening tool turns without
//! interpreting their wire timing. Only a successful witnessed settlement
//! can publish the binding; retries or a new input discard the candidate.

use std::collections::HashMap;

use demi_protocol::meta::ProjectReplyContext;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::project_result::{ProjectOpening, read_only};
use super::project_wait::{WAIT, single_text};

pub(super) struct ProjectReply {
    reply_source: Option<ReplySource>,
    opening: [u8; 32],
    system: Option<u64>,
    wait: Option<Wait>,
    phase: Phase,
}

struct Wait {
    context: ProjectReplyContext,
    digest: [u8; 32],
}

enum Phase {
    Open,
    Stream { timestamp: u64, text: Sha256 },
    Final(Reply),
    Ended(String, ReplySource),
    Settling(String, ReplySource),
}

pub(super) enum ReplySource {
    Project(ProjectReplyContext),
    Topic {
        link: demi_protocol::topics::TopicLinkV2,
        opening_id: String,
    },
}

struct Reply {
    id: String,
    timestamp: u64,
    text_blocks: [u8; 32],
}

pub(super) struct TerminalText {
    pub(super) stream: [u8; 32],
    pub(super) blocks: [u8; 32],
    nonempty: bool,
}

impl ProjectReply {
    pub(super) fn from_opening(opening: ProjectOpening, user: &Value, source_id: String) -> Self {
        Self {
            reply_source: if let Some(link) = opening.topic {
                Some(ReplySource::Topic {
                    link,
                    opening_id: source_id,
                })
            } else {
                opening
                    .provenance
                    .map(|project| ReplySource::Project(ProjectReplyContext { project, source_id }))
            },
            opening: fingerprint(user),
            system: opening.system,
            wait: None,
            phase: Phase::Open,
        }
    }

    pub(super) fn marker(slot: &mut Option<Self>, settled: bool) {
        if let Some(mut reply) = slot.take()
            && settled
            && let Phase::Ended(id, context) = reply.phase
        {
            reply.phase = Phase::Settling(id, context);
            *slot = Some(reply);
        }
    }

    pub(super) fn observe(
        slot: &mut Option<Self>,
        r: &Value,
        message_id: Option<&str>,
        wait_source: Option<&ProjectReplyContext>,
    ) -> Option<(String, ReplySource)> {
        let mut reply = slot.take()?;
        let message = &r["message"];
        reply.phase = match (reply.phase, r["type"].as_str()?) {
            (phase, "response") if read_only(&r["command"]) => phase,
            (phase, "entry_appended")
                if matches!(
                    r["entry"]["type"].as_str(),
                    Some("model_change" | "thinking_level_change" | "usage")
                ) =>
            {
                phase
            }
            (phase, "session_info_changed" | "thinking_level_changed") => phase,
            (Phase::Open, "message_start") if message["role"] == "assistant" => {
                // The initial snapshot may already look finished because Pi
                // serializes after asynchronous hooks. Its content is not
                // a substitute for the separately streamed text.
                Phase::Stream {
                    timestamp: message["timestamp"].as_u64()?,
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
                let event = &r["assistantMessageEvent"];
                if event["type"] == "text_delta" {
                    text.update(event["delta"].as_str()?.as_bytes());
                }
                Phase::Stream { timestamp, text }
            }
            (Phase::Stream { timestamp, text }, "message_end")
                if message["role"] == "assistant"
                    && message["timestamp"].as_u64() == Some(timestamp) =>
            {
                match message["stopReason"].as_str()? {
                    "toolUse" => Phase::Open,
                    "stop" => {
                        let terminal = nonempty_terminal_text(message)?;
                        let observed: [u8; 32] = text.finalize().into();
                        if observed != terminal.stream {
                            return None;
                        }
                        Phase::Final(Reply {
                            id: message_id?.to_owned(),
                            timestamp,
                            text_blocks: terminal.blocks,
                        })
                    }
                    _ => return None,
                }
            }
            (Phase::Open, "tool_execution_end") => {
                if let Some(context) = wait_source {
                    if reply.reply_source.is_some() || reply.wait.is_some() {
                        return None;
                    }
                    reply.wait = Some(Wait {
                        context: context.clone(),
                        digest: Sha256::digest(single_text(&r["result"]["content"])?.as_bytes())
                            .into(),
                    });
                }
                Phase::Open
            }
            (Phase::Open, "message_start" | "message_end") if message["role"] == "toolResult" => {
                Phase::Open
            }
            (
                Phase::Open,
                "tool_execution_start" | "tool_execution_update" | "turn_start" | "turn_end",
            ) => Phase::Open,
            (phase @ Phase::Final(_), "turn_end") => phase,
            (Phase::Final(final_reply), "agent_end") if r["willRetry"] == false => {
                let context = verify_manifest(
                    r["messages"].as_array()?,
                    reply.opening,
                    reply.system,
                    &final_reply,
                    reply.reply_source.take(),
                    reply.wait.take(),
                )?;
                Phase::Ended(final_reply.id, context)
            }
            (Phase::Settling(id, context), "agent_settled") if r["aborted"] == false => {
                return Some((id, context));
            }
            // Extra user, system or injected messages; retries, compaction,
            // queued input and unrecognized edges all leave the reply raw.
            _ => return None,
        };
        *slot = Some(reply);
        None
    }
}

pub(super) fn fingerprint(msg: &Value) -> [u8; 32] {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, msg).expect("writing JSON into SHA-256 cannot fail");
    hash.finalize().into()
}

fn nonempty_terminal_text(message: &Value) -> Option<TerminalText> {
    terminal_text(message).filter(|text| text.nonempty)
}

pub(super) fn terminal_text(message: &Value) -> Option<TerminalText> {
    (message["stopReason"] == "stop")
        .then(|| assistant_text(message))
        .flatten()
}

pub(super) fn assistant_text(message: &Value) -> Option<TerminalText> {
    if message["role"] != "assistant" {
        return None;
    }
    let mut stream = Sha256::new();
    let mut blocks = Sha256::new();
    let mut nonempty = false;
    for block in message["content"].as_array()? {
        match block["type"].as_str()? {
            "thinking" => {}
            "text" => {
                let text = block["text"].as_str()?;
                nonempty |= !text.trim().is_empty();
                stream.update(text.as_bytes());
                // Stream chunks need not match native content boundaries.
                // The terminal records, however, must agree on every block:
                // ["ab", "cd"] is not the same reply as ["a", "bcd"].
                blocks.update((text.len() as u64).to_be_bytes());
                blocks.update(text.as_bytes());
            }
            _ => return None,
        }
    }
    Some(TerminalText {
        stream: stream.finalize().into(),
        blocks: blocks.finalize().into(),
        nonempty,
    })
}

fn verify_manifest(
    mut messages: &[Value],
    opening: [u8; 32],
    system: Option<u64>,
    final_reply: &Reply,
    source: Option<ReplySource>,
    wait: Option<Wait>,
) -> Option<ReplySource> {
    if let Some(timestamp) = system {
        let (first, rest) = messages.split_first()?;
        if first["role"] != "system" || first["timestamp"].as_u64() != Some(timestamp) {
            return None;
        }
        messages = rest;
    }
    let [user, intermediate @ .., assistant] = messages else {
        return None;
    };
    if fingerprint(user) != opening
        || assistant["timestamp"].as_u64() != Some(final_reply.timestamp)
        || nonempty_terminal_text(assistant)?.blocks != final_reply.text_blocks
    {
        return None;
    }
    match (source, wait) {
        (Some(source), None) if reply_tool_turns(intermediate, None) => Some(source),
        (None, Some(wait)) if reply_tool_turns(intermediate, Some(&wait)) => {
            Some(ReplySource::Project(wait.context))
        }
        _ => None,
    }
}

fn tool_calls(message: &Value) -> Option<impl Iterator<Item = &Value>> {
    (message["role"] == "assistant" && message["stopReason"] == "toolUse")
        .then(|| message["content"].as_array())
        .flatten()
        .map(|blocks| blocks.iter().filter(|block| block["type"] == "toolCall"))
}

pub(super) fn report_tool_turns(messages: &[Value]) -> bool {
    // A report isn't a reply *to* one source: leads can read child results.
    tool_turns(messages, None, |_| true)
}

fn reply_tool_turns(messages: &[Value], wait: Option<&Wait>) -> bool {
    tool_turns(messages, wait, |name| !matches!(name, WAIT | "result"))
}

fn tool_turns(
    mut messages: &[Value],
    mut wait: Option<&Wait>,
    allowed: impl Fn(&str) -> bool,
) -> bool {
    while let Some((assistant, rest)) = messages.split_first() {
        if let Some(witness) = wait
            && let Some((result, more)) = rest.split_first()
            && standalone_wait(assistant, result, witness)
        {
            wait = None;
            messages = more;
            continue;
        }
        let Some(calls) = tool_calls(assistant) else {
            return false;
        };
        let mut expected = HashMap::new();
        for call in calls {
            let (Some(id), Some(name)) = (call["id"].as_str(), call["name"].as_str()) else {
                return false;
            };
            if id.is_empty()
                || name.is_empty()
                || !allowed(name)
                || expected.insert(id, name).is_some()
            {
                return false;
            }
        }
        if expected.is_empty() || expected.len() > rest.len() {
            return false;
        }
        let (results, more) = rest.split_at(expected.len());
        for result in results {
            let Some(id) = result["toolCallId"].as_str() else {
                return false;
            };
            if result["role"] != "toolResult"
                || !expected
                    .remove(id)
                    .is_some_and(|name| result["toolName"] == name)
            {
                return false;
            }
        }
        messages = more;
    }
    wait.is_none()
}

fn standalone_wait(assistant: &Value, result: &Value, wait: &Wait) -> bool {
    let id = &wait.context.source_id;
    let Some(mut calls) = tool_calls(assistant) else {
        return false;
    };
    calls
        .next()
        .is_some_and(|call| call["id"] == *id && call["name"] == WAIT)
        && calls.next().is_none()
        && result["role"] == "toolResult"
        && result["toolCallId"] == *id
        && result["toolName"] == WAIT
        && result["isError"] == false
        && single_text(&result["content"]).is_some_and(|text| {
            let digest: [u8; 32] = Sha256::digest(text.as_bytes()).into();
            digest == wait.digest
        })
}
