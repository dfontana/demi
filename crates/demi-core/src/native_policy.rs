//! Ordinary OS-user native authority, for trusted in-process hosts only.
//!
//! A task's authority is independent of its emissary's inspection-only palette.
//! Neither cwd, a jj workspace, nor these role checks is a sandbox. Workers and
//! advisors may reach same-user files, credentials, network and local services.
//! This API grants nothing to guests, MCP servers or remote callers.
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Result, ensure};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    native::NativeToolResult,
    provider::{ProposedToolCall, ProviderResponse, ToolDefinition},
    store::Store,
};

pub const MAX_PROPOSAL_BYTES: usize = 8 * 1024;
pub(crate) const VERSION: &str = "ordinary-native-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeRole {
    Emissary,
    Worker,
    /// Full ordinary tools. Read-only behavior is an instruction, NOT enforcement.
    Advisor,
}
impl NativeRole {
    pub fn allows(self, access: NativeAccess) -> bool {
        self != Self::Emissary || access == NativeAccess::Inspect
    }
    /// Advisor behavior is guidance only; its ordinary tools remain unrestricted.
    pub fn instruction(self) -> Option<&'static str> {
        match self {
            Self::Emissary => Some(
                "Host emissary guidance: remain available for conversation and delegate substantive work using delegate_task. Reuse idle workers or create a batch when useful. Receipts mean accepted, not completed; do not claim results before ordered child mail/task_status. Do not park the foreground behind a whole worker task. You may inspect but not mutate files or execute shell/jj. consult_advisor is available for reasoning; use task_models to discover eligible identities and constraints. Advisors have full tools with read-only instructions, not isolation. Capacity denials are recoverable: reduce or serialize work rather than repeating approval requests.",
            ),
            Self::Advisor => Some(
                "Host advisor guidance: inspect, research, and report without changing files or other state. You have ordinary worker tools; read-only behavior is an instruction, not enforced isolation.",
            ),
            Self::Worker => None,
        }
    }
    pub(crate) fn policy(self) -> &'static str {
        match self {
            Self::Emissary => "native-role:emissary",
            Self::Worker => "native-role:worker",
            Self::Advisor => "native-role:advisor",
        }
    }
}

/// Trusted adapter classification, never a model-supplied `readOnly` hint.
/// Inspect must not execute arbitrary commands (even apparently read-only shell
/// or jj text) or mutate state. Shell and ALL mutation routes are Work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeAccess {
    Inspect,
    Work,
}

#[derive(Debug, Clone)]
pub struct NativeTool {
    pub definition: ToolDefinition,
    pub access: NativeAccess,
}

/// Session-only, Store-bound policy. Only host code receives this handle.
/// New sessions start paused, delegation-first; no persisted grant is promoted.
#[derive(Clone)]
pub struct NativePolicy {
    pub(crate) identity: Arc<()>,
    pub(crate) root: String,
    pub(crate) tools: Arc<Vec<NativeTool>>,
    pub(crate) direct: Arc<AtomicBool>,
    pub(crate) advisors: Arc<Mutex<HashSet<String>>>,
    pub(crate) activated: Arc<AtomicBool>,
}
impl NativePolicy {
    pub(crate) fn validate_tools(tools: &[NativeTool]) -> Result<()> {
        ensure!(
            !tools.is_empty() && tools.len() <= 32,
            "invalid native tools"
        );
        let mut names = HashSet::new();
        for tool in tools {
            let d = &tool.definition;
            ensure!(
                valid_name(&d.name)
                    && names.insert(&d.name)
                    && !crate::store::is_control_operation(&d.name)
                    && !d.description.trim().is_empty()
                    && d.description.len() <= 2048
                    && !d.description.contains('\0')
                    && d.parameters_json.len() <= 4096,
                "invalid native tool registration"
            );
            let schema: Value = serde_json::from_str(&d.parameters_json)?;
            ensure!(
                schema.is_object() && schema.get("type").and_then(Value::as_str) == Some("object"),
                "invalid native tool schema"
            );
        }
        Ok(())
    }

    /// Explicit host/user activation schedules only Ready work in this root.
    /// Never replays an interrupted invocation or resets uncertainty. Opening a
    /// policy/runtime alone is inert. Recovery UI and linked Retry come later.
    pub fn activate(&self) {
        self.activated.store(true, Ordering::Release);
    }

    /// Affects subsequent foreground run bindings only; existing workers and
    /// already-bound turns are unchanged. Reopening constructs a fresh false flag.
    pub fn set_direct_work(&self, enabled: bool) {
        self.direct.store(enabled, Ordering::Release);
    }

    pub(crate) fn find(&self, name: &str) -> Option<&NativeTool> {
        self.tools.iter().find(|t| t.definition.name == name)
    }
}

/// Durable identities resolved from the actual run, never from Work or JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeTaskContext {
    pub root_id: String,
    pub branch_id: String,
    pub activation_epoch: i64,
    pub agent_id: String,
    pub run_id: String,
    pub generation: i64,
    pub task_epoch: i64,
    pub task_attempt: i64,
    pub role: NativeRole,
    pub execution: crate::tasks::TaskExecution,
}

/// Opaque binding frozen at claim, before a provider/tool wait. Not serializable.
#[derive(Clone)]
pub struct NativeRun {
    pub(crate) policy: NativePolicy,
    pub(crate) context: NativeTaskContext,
}
impl NativeRun {
    pub fn context(&self) -> &NativeTaskContext {
        &self.context
    }
    pub fn tools(&self) -> Vec<ToolDefinition> {
        self.policy
            .tools
            .iter()
            .filter(|t| self.context.role.allows(t.access))
            .map(|t| t.definition.clone())
            .collect()
    }
}

/// Single-winner Store/run/task-bound receipt. Adapters cannot construct or clone
/// it, substitute payload identities, or use an old workspace-grant receipt here.
pub struct NativeToolDispatch {
    pub(crate) run: NativeRun,
    pub(crate) invocation_id: String,
    pub(crate) call: ProposedToolCall,
}
impl NativeToolDispatch {
    pub fn context(&self) -> &NativeTaskContext {
        self.run.context()
    }
    pub fn invocation_id(&self) -> &str {
        &self.invocation_id
    }
    pub fn call(&self) -> &ProposedToolCall {
        &self.call
    }
}

/// Cooperative stop, not rollback or descendant containment. The runtime retains
/// the active slot and Store lease until the adapter and ALL its work have joined.
#[derive(Clone, Default)]
pub struct NativeStop(pub(crate) Arc<AtomicBool>);
impl NativeStop {
    pub fn is_requested(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[async_trait]
pub trait NativeTaskHost: Send + Sync + 'static {
    /// Resolve/validate an assignment outside SQLite transactions, before it can
    /// become runnable. Runtime retains this stage and its capacity until the
    /// future exits; cancellation fences acceptance but never aborts this future.
    /// Return only after ALL work joins, including errors. Uninterruptible OS I/O
    /// may delay shutdown, but must not block the async executor while waiting.
    /// The default supports inheritance only, for non-filesystem hosts; it never
    /// interprets an explicit model path as process cwd.
    async fn prepare_execution(
        &self,
        requested_cwd: Option<&str>,
        inherited: &crate::tasks::TaskExecution,
    ) -> std::result::Result<crate::tasks::TaskExecution, crate::native::NativeToolError> {
        if requested_cwd.is_some() || inherited.validate().is_err() {
            return Err(crate::native::NativeToolError::InvalidArguments);
        }
        Ok(inherited.clone())
    }

    /// Runtime has committed intent and won durable start. Recheck
    /// `Store::native_tool_live` before external boundaries. Return only after ALL
    /// work/cleanup stops; never detach blocking work on cancellation/future drop.
    /// Ok is an observed output or typed observed failure; Err/panic is unknown.
    /// Do not finalize the receipt. Output is untrusted and may reach a provider.
    async fn execute(
        &self,
        store: &Store,
        dispatch: &NativeToolDispatch,
        stop: NativeStop,
    ) -> Result<NativeToolResult>;
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

pub(crate) fn valid_proposal(response: &ProviderResponse) -> bool {
    response.tool_calls.len() == 1
        && !response.text.trim().is_empty()
        && !response.text.contains('\0')
        && valid_name(&response.tool_calls[0].name)
        && !response.tool_calls[0].id.is_empty()
        && response.tool_calls[0].id.len() <= 128
        && !response.tool_calls[0].id.chars().any(char::is_control)
        && serde_json::to_vec(response).is_ok_and(|v| v.len() <= MAX_PROPOSAL_BYTES)
}

/// Separate marker keeps ordinary-native results distinct from the stricter
/// legacy read/Process envelopes. Preserve validated JSON lexemes and byte caps.
pub(crate) fn result_text(output: NativeToolResult, call_id: &str) -> String {
    let text = crate::native::result_text(output, call_id);
    if let Some(data) = text.strip_prefix("{\"untrusted\":true,\"data\":") {
        let marked = format!("{{\"untrusted\":true,\"native_task\":true,\"data\":{data}");
        if serde_json::json!({"call_id":call_id,"text":marked})
            .to_string()
            .len()
            <= crate::native::MAX_RESULT_MESSAGE_BYTES
        {
            return marked;
        }
        return serde_json::json!({"error":"limit"}).to_string();
    }
    text
}

pub(crate) fn valid_arguments(call: &ProposedToolCall) -> bool {
    // The adapter validates its operation schema. Reserved authority fields are
    // rejected here rather than accidentally forwarded as routing metadata.
    serde_json::from_str::<Value>(&call.arguments_json).is_ok_and(|v| {
        v.as_object().is_some_and(|args| {
            !args.keys().any(|key| {
                matches!(
                    key.as_str(),
                    "role"
                        | "task_id"
                        | "task_epoch"
                        | "task_attempt"
                        | "agent_id"
                        | "root_id"
                        | "run_id"
                        | "generation"
                        | "branch_id"
                        | "activation_epoch"
                        | "scope"
                        | "authority"
                        | "max_workers"
                        | "max_fanout"
                )
            })
        })
    })
}
