//! Native task orchestration contracts. No provider-pool or frontend dependencies.
use serde::{Deserialize, Serialize};

use crate::ProviderSelection;

/// Workers and advisors share these bounds; the foreground has an independent slot.
/// Waiting/queued records are not active turns. Fanout is the number of assignments
/// in one delegation call, not a lifetime child count. The assigning worker yields
/// its slot at the receipt boundary. Overrides expire with the Store session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerLimits {
    pub concurrent: u32,
    pub fanout: u32,
}
impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            concurrent: 4,
            fanout: 4,
        }
    }
}
impl WorkerLimits {
    pub const CEILING: u32 = 32;
    pub fn validate(self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (1..=Self::CEILING).contains(&self.concurrent)
                && (1..=Self::CEILING).contains(&self.fanout),
            "worker limits must be between 1 and 32"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskModelRequest {
    #[serde(default)]
    pub cheap: bool,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub minimum_context_window: Option<u32>,
}

/// Non-secret, immutable model identity/constraints pinned to a task assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskModel {
    pub selection: ProviderSelection,
    pub thinking: Option<String>,
    pub minimum_context_window: Option<u32>,
}

/// Host-advertised, non-secret eligible identities. Context sizes are registry
/// metadata, not live provider guarantees or measured cost/quality information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskModelOption {
    pub selection: ProviderSelection,
    pub context_window: Option<u32>,
    pub thinking_levels: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskModelCatalog {
    pub default: Option<ProviderSelection>,
    pub cheap: Option<ProviderSelection>,
    pub models: Vec<TaskModelOption>,
}

/// Immutable starting directory for a task epoch (including all linked attempts).
/// Hosts canonicalize and validate it before admission; core performs no OS I/O.
/// This is execution context, not confinement or a filesystem identity/CAS claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskExecution {
    pub cwd: std::path::PathBuf,
}
impl TaskExecution {
    pub fn validate(&self) -> anyhow::Result<()> {
        let cwd = self
            .cwd
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid execution directory"))?;
        anyhow::ensure!(
            self.cwd.is_absolute(),
            "execution directory must be absolute"
        );
        crate::store::bounded(cwd, 1024, "execution directory")?;
        // Status includes both this pin and the assigning run's execution pin.
        // Reserve for JSON-in-JSON control results rather than letting escaped
        // filenames turn an accepted assignment into unreportable metadata.
        anyhow::ensure!(
            serde_json::to_vec(&serde_json::to_string(cwd)?)?.len() <= 4096,
            "execution directory exceeds encoded metadata budget"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskAssignment {
    pub name: String,
    pub prompt: String,
    pub worker_id: Option<String>,
    /// Relative paths resolve against the assigning task, never process cwd.
    /// Omission inherits the parent, or retains the exact pin when reusing.
    pub working_directory: Option<String>,
    #[serde(default)]
    pub model: TaskModelRequest,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegateTasks {
    pub tasks: Vec<TaskAssignment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapacityRequest {
    pub id: i64,
    pub requested: WorkerLimits,
    pub current: WorkerLimits,
    pub decision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub agent_id: String,
    pub branch_id: String,
    pub task_epoch: i64,
    pub task_attempt: i64,
    pub role: crate::native_policy::NativeRole,
    pub model: TaskModel,
    pub execution: TaskExecution,
    /// Exact managed ownership record, if assigned; inspect jj_workspace_status
    /// for immutable base/result and original lifecycle provenance.
    pub managed_workspace_id: Option<String>,
    pub assigned_by: String,
    pub call_id: String,
    /// Frozen source run, attempt, generation, and role. Delegation uses its
    /// assigning run; an explicit recovery record uses the interrupted source
    /// (see recovery_linked_attempt), not a claim that the old provider retried.
    /// Never inferred from
    /// the worker's current parent or the foreground's current direct-mode toggle.
    pub origin: crate::native_policy::NativeTaskContext,
}

pub(crate) struct TaskDispatch {
    pub run: crate::native_policy::NativeRun,
    pub models: Vec<Result<TaskModel, String>>,
    pub executions: Vec<Result<TaskExecution, crate::native::NativeToolError>>,
    pub catalog: Option<TaskModelCatalog>,
}

pub(crate) fn is_task_control(name: &str) -> bool {
    matches!(
        name,
        "delegate_task" | "consult_advisor" | "task_status" | "task_models"
    )
}

pub(crate) fn assignments(call: &crate::ProposedToolCall) -> anyhow::Result<Vec<TaskAssignment>> {
    let tasks = if call.name == "consult_advisor" {
        vec![serde_json::from_str::<TaskAssignment>(
            &call.arguments_json,
        )?]
    } else {
        serde_json::from_str::<DelegateTasks>(&call.arguments_json)?.tasks
    };
    anyhow::ensure!(
        !tasks.is_empty() && tasks.len() <= WorkerLimits::CEILING as usize,
        "provide 1..32 tasks"
    );
    for task in &tasks {
        crate::store::bounded(&task.name, 256, "task name")?;
        crate::store::bounded(&task.prompt, 4096, "task prompt")?;
        if let Some(id) = &task.worker_id {
            crate::store::bounded(id, 128, "worker id")?;
        }
        if let Some(cwd) = &task.working_directory {
            crate::store::bounded(cwd, 1024, "working directory")?;
        }
    }
    Ok(tasks)
}
