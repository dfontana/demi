//! Ordinary native tools use the exact durable execution assignment carried by
//! the opaque dispatch, never a launch-global host cwd. This is not confinement.
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use demi_core::{
    Store,
    native::{NativeToolError, NativeToolResult},
    native_policy::{NativeStop, NativeTaskHost, NativeTool, NativeToolDispatch},
    tasks::TaskExecution,
};

use crate::{native_files::NativeFileHost, shell::ShellHost, task_execution};

#[derive(Default)]
pub struct OrdinaryNativeHost {
    files: NativeFileHost,
    shell: ShellHost,
}

impl OrdinaryNativeHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Explicit host startup preparation; canonicalization/validation is joined
    /// blocking work, not SQLite work or a change to the process directory.
    pub async fn execution(cwd: impl Into<PathBuf>) -> Result<TaskExecution> {
        task_execution::launch(cwd.into())
            .await
            .map_err(|_| anyhow!("native task working directory unavailable or invalid"))
    }

    /// Joined, inert recovery directory lookup. Inspect actual shared jj metadata,
    /// including linked workspaces, without invoking jj or changing global cwd.
    pub async fn recovery_directory(
        request: demi_core::recovery::RecoveryDirectoryRequest,
        confirmed: Option<demi_core::recovery::RecoveryDirectory>,
    ) -> Result<demi_core::recovery::RecoveryDirectory> {
        task_execution::blocking(move || -> Result<_> {
            let cwd = std::fs::canonicalize(&request.requested)?;
            let execution = TaskExecution { cwd };
            task_execution::validate(&execution).map_err(|_| anyhow!("invalid directory"))?;
            let repository = if execution.cwd.ancestors().any(|p| p.join(".jj").symlink_metadata().is_ok()) {
                Some(crate::managed_jj::repository(&execution.cwd)?)
            } else { None };
            let prepared = demi_core::recovery::RecoveryDirectory { request, execution, repository };
            if let Some(prior) = confirmed { anyhow::ensure!(prior == prepared, "directory changed after confirmation"); }
            Ok(prepared)
        }).await.map_err(|_| anyhow!("recovery directory unavailable"))?
        .map_err(|_| anyhow!("Recovery directory unavailable, not a directory, changed, or jj identity unverifiable; choose an existing absolute directory again. Old work unchanged."))
    }

    pub fn tools(&self) -> Vec<NativeTool> {
        let mut tools = self.files.tools();
        tools.extend(ShellHost::tools());
        tools.extend(crate::managed_jj::tools());
        tools
    }
}

#[async_trait]
impl NativeTaskHost for OrdinaryNativeHost {
    async fn prepare_execution(
        &self,
        requested_cwd: Option<&str>,
        inherited: &TaskExecution,
    ) -> std::result::Result<TaskExecution, NativeToolError> {
        task_execution::prepare(requested_cwd, inherited).await
    }

    async fn execute(
        &self,
        store: &Store,
        dispatch: &NativeToolDispatch,
        stop: NativeStop,
    ) -> Result<NativeToolResult> {
        if matches!(
            dispatch.call().name.as_str(),
            "jj_workspace" | "jj_workspace_status"
        ) {
            crate::managed_jj::execute(store, dispatch, stop).await
        } else if dispatch.call().name == "shell" {
            self.shell.execute(store, dispatch, stop).await
        } else {
            self.files.execute(store, dispatch, stop).await
        }
    }
}
