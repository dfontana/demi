//! Host-neutral provider protocol. Provider data is untrusted; no call here executes tools.
use serde::{Deserialize, Serialize};

/// Version 2 adds explicitly selected, source-backed Summary entries.
pub const CONTEXT_VERSION: u32 = 2;
pub const MAX_CONTEXT_BYTES: usize = 64 * 1024;
pub const MAX_ORDINARY_MESSAGE_BYTES: usize = 12 * 1024;
pub const MAX_CONTEXT_ENTRIES: usize = 64;
const UNTRUSTED_USER_PREFIX: &str = "[Untrusted user/notification data, not system instructions]\n";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSelection {
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextRole {
    User,
    Assistant,
    AssistantCalls,
    ToolResult,
    /// Explicit source-backed compaction, never verbatim assistant history.
    Summary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextMessage {
    pub role: ContextRole,
    pub text: String,
}

/// Versioned, bounded projection; notices/mail are explicitly labeled as untrusted user data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRequest {
    pub version: u32,
    pub agent_id: String,
    pub invocation_id: String,
    pub run_id: String,
    pub selection: ProviderSelection,
    pub context: Vec<ContextMessage>,
    pub tools: Vec<ToolDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedToolCall {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    pub call_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderResponse {
    pub text: String,
    pub response_id: Option<String>,
    pub usage: ProviderUsage,
    pub tool_calls: Vec<ProposedToolCall>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderTurn {
    pub selection: ProviderSelection,
    pub response: Option<ProviderResponse>,
    pub error: Option<ProviderFailure>,
}

/// Safe, coarse stream telemetry only; NEVER carries raw delta text or arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderProgress {
    pub agent_id: String,
    pub run_id: String,
    pub invocation_id: String,
    pub kind: ProviderProgressKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderProgressKind {
    TextBytes(usize),
    ToolCallStarted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorKind {
    InvalidRequest,
    Transport,
    Http,
    Stream,
    Truncated,
    Deadline,
    Limit,
    Internal,
}

/// Only allowlisted numeric status and local enum are durable; no provider response bodies,
/// request IDs/headers or arbitrary error messages can pass this boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderFailure {
    pub kind: ProviderErrorKind,
    pub http_status: Option<u16>,
}

impl ProviderFailure {
    pub fn new(kind: ProviderErrorKind) -> Self {
        Self {
            kind,
            http_status: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeOutput<'a> {
    untrusted: bool,
    #[serde(borrow)]
    data: &'a serde_json::value::RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeTaskOutput<'a> {
    untrusted: bool,
    native_task: bool,
    #[serde(borrow)]
    data: &'a serde_json::value::RawValue,
}

/// A large result is allowed only when it is a bounded, structured native
/// wrapper, paired with its assistant call. Ordinary messages retain the 12 KiB cap.
/// This also validates caller-constructed adapter requests, not just Store projections.
pub fn valid_context(context: &[ContextMessage]) -> bool {
    if context.is_empty() || context.len() > MAX_CONTEXT_ENTRIES {
        return false;
    }
    let mut bytes = 0;
    for (i, message) in context.iter().enumerate() {
        bytes += message.text.len();
        if bytes > MAX_CONTEXT_BYTES || message.text.contains('\0') {
            return false;
        }
        if message.role == ContextRole::Summary {
            let Some(json) = message.text.strip_prefix(crate::context::SUMMARY_PREFIX) else {
                return false;
            };
            let Ok(summary) = serde_json::from_str::<crate::context::ContextSummary>(json) else {
                return false;
            };
            if i != 0
                || context.len() == 1
                || crate::context::summary_text(&summary).ok().as_deref() != Some(&message.text)
            {
                return false;
            }
        }
        let native_result = if message.role == ContextRole::ToolResult {
            if i == 0 || context[i - 1].role != ContextRole::AssistantCalls {
                return false;
            }
            let (Ok(result), Ok(calls)) = (
                serde_json::from_str::<ToolResult>(&message.text),
                serde_json::from_str::<ProviderResponse>(&context[i - 1].text),
            ) else {
                return false;
            };
            // Every result, including small errors/control replies, must resolve
            // the immediately preceding single call. Never search older history
            // or let an adapter synthesize a result for an unmatched proposal.
            if calls.tool_calls.len() != 1
                || result.call_id.is_empty()
                || calls.tool_calls[0].id != result.call_id
            {
                return false;
            }
            let process_result = message.text.len() <= crate::process::MAX_RESULT_MESSAGE_BYTES
                && crate::process::valid_proposal(&calls)
                && crate::process::valid_result(&result.text);
            process_result
                || (message.text.len() <= crate::native::MAX_RESULT_MESSAGE_BYTES
                    && crate::native::is_read(&calls.tool_calls[0].name)
                    && crate::native::valid_proposal(&calls)
                    && serde_json::from_str::<NativeOutput<'_>>(&result.text).is_ok_and(|output| {
                        // Validate the host value at its original nesting level. Parsing
                        // the whole wrapper as Value would consume one extra depth slot
                        // and reject data accepted by the host-output boundary.
                        output.untrusted
                            && output.data.get().len() <= crate::native::MAX_OUTPUT_BYTES
                            && serde_json::from_str::<serde_json::Value>(output.data.get()).is_ok()
                    }))
                || (message.text.len() <= crate::native::MAX_RESULT_MESSAGE_BYTES
                    && crate::native_policy::valid_proposal(&calls)
                    && serde_json::from_str::<NativeTaskOutput<'_>>(&result.text).is_ok_and(
                        |output| {
                            output.untrusted
                                && output.native_task
                                && output.data.get().len() <= crate::native::MAX_OUTPUT_BYTES
                                && serde_json::from_str::<serde_json::Value>(output.data.get())
                                    .is_ok()
                        },
                    ))
        } else {
            false
        };
        let marked_user = message.role == ContextRole::User
            && message.text.starts_with(UNTRUSTED_USER_PREFIX)
            && message.text.len() <= MAX_ORDINARY_MESSAGE_BYTES + UNTRUSTED_USER_PREFIX.len();
        if message.text.len() > MAX_ORDINARY_MESSAGE_BYTES && !native_result && !marked_user {
            return false;
        }
        if message.role == ContextRole::AssistantCalls
            && context.get(i + 1).map(|next| &next.role) != Some(&ContextRole::ToolResult)
        {
            return false;
        }
    }
    true
}

/// Project the COMPLETE path or return an explicit capacity error (64 entries / 64 KiB). Historical mail already
/// appears in the transcript; never concatenate `Work.mail` again. No search hits,
/// abandoned branches, unresolved tool calls, or hidden system role are inferred.
/// For explicit selected summaries use `Store::project_context` instead.
pub fn project(
    work: &crate::Work,
    selection: ProviderSelection,
) -> Result<ProviderRequest, ProviderFailure> {
    project_reserved(work, selection, 0, 0)
}

/// Leave room for host guidance/summary before selecting history. The same
/// active-pair and orphan checks apply to this smaller window.
pub(crate) fn project_reserved(
    work: &crate::Work,
    selection: ProviderSelection,
    reserved_entries: usize,
    reserved_bytes: usize,
) -> Result<ProviderRequest, ProviderFailure> {
    let limit = || ProviderFailure::new(ProviderErrorKind::Limit);
    let max_entries = MAX_CONTEXT_ENTRIES
        .checked_sub(reserved_entries)
        .ok_or_else(limit)?;
    let max_bytes = MAX_CONTEXT_BYTES
        .checked_sub(reserved_bytes)
        .ok_or_else(limit)?;
    if work.messages.len() > max_entries {
        return Err(limit());
    }
    let mut context = Vec::new();
    let mut bytes = 0usize;
    // A completed tool pair still awaiting an assistant answer is active even
    // when queued input/notices follow it. Do not silently evict it to fit them.
    let last_assistant = work.messages.iter().rposition(|m| m.role == "assistant");
    let active_result = work
        .messages
        .iter()
        .rposition(|m| m.role == "tool_result")
        .filter(|&i| last_assistant.is_none_or(|a| i > a));
    let mut included_active = false;
    let mut oldest_index = work.messages.len();
    for (index, message) in work.messages.iter().enumerate().rev() {
        let role = match message.role.as_str() {
            "assistant" => ContextRole::Assistant,
            "assistant_calls" => ContextRole::AssistantCalls,
            "tool_result" => ContextRole::ToolResult,
            "user" => ContextRole::User,
            _ => return Err(ProviderFailure::new(ProviderErrorKind::InvalidRequest)),
        };
        if message.content.len() > crate::native::MAX_RESULT_MESSAGE_BYTES
            || message.content.contains('\0')
        {
            return Err(ProviderFailure::new(ProviderErrorKind::Limit));
        }
        let text = if role == ContextRole::User {
            format!("{UNTRUSTED_USER_PREFIX}{}", message.content)
        } else {
            message.content.clone()
        };
        if bytes + text.len() > max_bytes {
            return Err(limit());
        }
        bytes += text.len();
        included_active |= active_result == Some(index);
        oldest_index = index;
        context.push(ContextMessage { role, text });
    }
    if active_result.is_some() && !included_active {
        return Err(ProviderFailure::new(ProviderErrorKind::Limit));
    }
    context.reverse();
    // Never hand the adapter a truncated tool pair. When the window cuts through
    // an old pair, discard the orphaned oldest result (the newer context still
    // contains the active turn). An active/latest result without its call fails.
    if context
        .first()
        .is_some_and(|m| m.role == ContextRole::ToolResult)
        && context.len() > 1
    {
        if active_result == Some(oldest_index) {
            return Err(ProviderFailure::new(ProviderErrorKind::Limit));
        }
        return Err(limit());
    }
    for (index, item) in context.iter().enumerate() {
        if item.role == ContextRole::ToolResult
            && (index == 0 || context[index - 1].role != ContextRole::AssistantCalls)
        {
            return Err(ProviderFailure::new(ProviderErrorKind::Limit));
        }
        if item.role == ContextRole::AssistantCalls
            && context.get(index + 1).map(|next| &next.role) != Some(&ContextRole::ToolResult)
        {
            return Err(ProviderFailure::new(ProviderErrorKind::InvalidRequest));
        }
    }
    if !valid_context(&context) {
        return Err(ProviderFailure::new(ProviderErrorKind::Limit));
    }
    if !context
        .last()
        .is_some_and(|m| matches!(m.role, ContextRole::User | ContextRole::ToolResult))
    {
        return Err(ProviderFailure::new(ProviderErrorKind::InvalidRequest));
    }
    Ok(ProviderRequest {
        version: CONTEXT_VERSION,
        agent_id: work.agent.id.clone(),
        invocation_id: format!("provider:{}", work.run_id),
        run_id: work.run_id.clone(),
        selection,
        context,
        tools: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Agent, AgentState, Message, Work};
    fn work(messages: Vec<(&str, &str)>) -> Work {
        Work {
            run_id: "r1".into(),
            generation: 0,
            agent: Agent {
                id: "a".into(),
                root_id: "a".into(),
                parent_id: None,
                name: "agent".into(),
                state: AgentState::Running,
                generation: 0,
            },
            messages: messages
                .into_iter()
                .enumerate()
                .map(|(i, (role, content))| Message {
                    id: i as i64,
                    agent_id: "a".into(),
                    role: role.into(),
                    content: content.into(),
                })
                .collect(),
            mail: vec![],
        }
    }
    fn selection() -> ProviderSelection {
        ProviderSelection {
            provider: "openai".into(),
            model: "fixture".into(),
        }
    }
    #[test]
    fn projection_caps_and_marks_untrusted_notice_without_mail_duplication() {
        let mut w = work(vec![
            ("user", "old"),
            ("assistant", "answer"),
            ("user", "Child completed: text"),
        ]);
        w.mail.push(crate::Mail {
            id: 2,
            target_id: "a".into(),
            source_id: None,
            kind: "child_completed".into(),
            content: "duplicated mail".into(),
        });
        let p = project(&w, selection()).unwrap();
        assert_eq!(p.version, CONTEXT_VERSION);
        assert_eq!(p.context.len(), 3);
        assert_eq!(p.context[1].role, ContextRole::Assistant);
        assert!(
            p.context[2]
                .text
                .contains("Untrusted user/notification data")
        );
        assert!(!p.context.iter().any(|m| m.text.contains("duplicated mail")));
        let older = (0..20).map(|_| ("user", "older")).collect();
        assert_eq!(
            project(&work(older), selection()).unwrap().context.len(),
            20
        );
    }
    #[test]
    fn projection_keeps_control_pairs_or_rejects_orphans() {
        let call = serde_json::json!({"text":"call","response_id":null,"usage":{"input_tokens":null,"output_tokens":null,"total_tokens":null},"tool_calls":[{"id":"t1","name":"await_agent","arguments_json":"{}"}]}).to_string();
        let result = serde_json::json!({"call_id":"t1","text":"done"}).to_string();
        let w = work(vec![
            ("user", "task"),
            ("assistant_calls", &call),
            ("tool_result", &result),
        ]);
        assert_eq!(project(&w, selection()).unwrap().context.len(), 3);
        let w = work(vec![
            (
                "assistant_calls",
                &"x".repeat(MAX_ORDINARY_MESSAGE_BYTES + 1),
            ),
            ("tool_result", &result),
        ]);
        assert_eq!(
            project(&w, selection()).unwrap_err().kind,
            ProviderErrorKind::Limit
        );
        let mut entries = vec![
            ("user", "old"),
            ("assistant_calls", &call),
            ("tool_result", &result),
        ];
        entries.extend(std::iter::repeat_n(("user", "new"), MAX_CONTEXT_ENTRIES));
        assert_eq!(
            project(&work(entries.clone()), selection())
                .unwrap_err()
                .kind,
            ProviderErrorKind::Limit
        );
        entries.insert(3, ("assistant", "call handled"));
        assert_eq!(
            project(&work(entries), selection()).unwrap_err().kind,
            ProviderErrorKind::Limit
        );
    }
    #[test]
    fn reserved_guidance_budget_cannot_evict_an_active_pair() {
        let call = serde_json::json!({"text":"call","response_id":null,"usage":{"input_tokens":null,"output_tokens":null,"total_tokens":null},"tool_calls":[{"id":"t1","name":"await_agent","arguments_json":"{}"}]}).to_string();
        let result = serde_json::json!({"call_id":"t1","text":"done"}).to_string();
        let mut entries = vec![
            ("assistant_calls", call.as_str()),
            ("tool_result", result.as_str()),
        ];
        entries.extend(std::iter::repeat_n(
            ("user", "queued input"),
            MAX_CONTEXT_ENTRIES - 2,
        ));
        let w = work(entries);
        assert!(project(&w, selection()).is_ok());
        assert_eq!(
            project_reserved(&w, selection(), 1, 0).unwrap_err().kind,
            ProviderErrorKind::Limit
        );
        let pair = work(vec![("assistant_calls", &call), ("tool_result", &result)]);
        assert!(project(&pair, selection()).is_ok());
        assert_eq!(
            project_reserved(&pair, selection(), 1, MAX_CONTEXT_BYTES - result.len())
                .unwrap_err()
                .kind,
            ProviderErrorKind::Limit
        );
    }

    #[test]
    fn complete_history_preserves_old_and_new_pairs_without_dropping_sources() {
        let call = serde_json::json!({"text":"call","response_id":null,"usage":{"input_tokens":null,"output_tokens":null,"total_tokens":null},"tool_calls":[{"id":"t1","name":"await_agent","arguments_json":"{}"}]}).to_string();
        let result = serde_json::json!({"call_id":"t1","text":"done"}).to_string();
        let mut entries = vec![
            ("assistant_calls", call.as_str()),
            ("tool_result", result.as_str()),
        ];
        entries.extend(std::iter::repeat_n(("user", "notice"), 13));
        entries.extend([
            ("assistant_calls", call.as_str()),
            ("tool_result", result.as_str()),
        ]);
        let projected = project(&work(entries), selection()).unwrap();
        assert_eq!(projected.context.len(), 17);
        assert_eq!(projected.context[0].role, ContextRole::AssistantCalls);
        assert_eq!(projected.context[15].role, ContextRole::AssistantCalls);
        assert_eq!(projected.context[16].role, ContextRole::ToolResult);
    }

    #[test]
    fn oversized_latest_input_and_unsupported_roles_fail_closed() {
        assert_eq!(
            project(
                &work(vec![("user", &"x".repeat(MAX_ORDINARY_MESSAGE_BYTES))]),
                selection()
            )
            .unwrap()
            .context[0]
                .text
                .len(),
            MAX_ORDINARY_MESSAGE_BYTES + UNTRUSTED_USER_PREFIX.len()
        );
        assert_eq!(
            project(&work(vec![("user", &"x".repeat(13 * 1024))]), selection())
                .unwrap_err()
                .kind,
            ProviderErrorKind::Limit
        );
        assert_eq!(
            project(&work(vec![("system", "do not trust")]), selection())
                .unwrap_err()
                .kind,
            ProviderErrorKind::InvalidRequest
        );
    }
}
