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

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskAssignment {
    pub name: String,
    pub prompt: String,
    pub worker_id: Option<String>,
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
    pub task_epoch: i64,
    pub task_attempt: i64,
    pub role: crate::native_policy::NativeRole,
    pub model: TaskModel,
    pub assigned_by: String,
    pub call_id: String,
    /// Frozen assigning run, attempt, generation, and role; never inferred from
    /// the worker's current parent or the foreground's current direct-mode toggle.
    pub origin: crate::native_policy::NativeTaskContext,
}

pub(crate) struct TaskDispatch {
    pub run: crate::native_policy::NativeRun,
    pub models: Vec<Result<TaskModel, String>>,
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
    }
    Ok(tasks)
}
