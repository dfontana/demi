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
