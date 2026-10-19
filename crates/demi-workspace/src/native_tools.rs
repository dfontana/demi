//! Composition of the ordinary-native filesystem and Unix-shell task hosts.
//!
//! The combined host adds no authority of its own: both adapters use the same assigned
//! starting directory and each revalidates the core dispatch before external work. The
//! core's Inspect/Work classification keeps file writes and shell unavailable to the
//! default emissary role.

use std::path::PathBuf;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use demi_core::{
    Store,
    native::NativeToolResult,
    native_policy::{NativeStop, NativeTaskHost, NativeTool, NativeToolDispatch},
};

use crate::{native_files::NativeFileHost, shell::ShellHost};

/// Unified host for DMI-035 ordinary files plus DMI-036 Unix shell.
pub struct OrdinaryNativeHost {
    files: NativeFileHost,
    shell: ShellHost,
}

impl OrdinaryNativeHost {
    /// Bind both adapters to the same fixed assigned cwd. Neither adapter confines
    /// absolute paths or `..`; authority remains the launching OS user's authority.
    pub fn new(cwd: impl Into<PathBuf>) -> Result<Self> {
        let cwd = std::fs::canonicalize(cwd.into())
            .map_err(|_| anyhow!("native task cwd unavailable"))?;
        Ok(Self {
            files: NativeFileHost::new(cwd.clone())?,
            shell: ShellHost::new(cwd)?,
        })
    }

    /// Return all host definitions with the access classes used by native role policy.
    pub fn tools(&self) -> Vec<NativeTool> {
        let mut tools = self.files.tools();
        tools.extend(ShellHost::tools());
        tools
    }
}

#[async_trait]
impl NativeTaskHost for OrdinaryNativeHost {
    async fn execute(
        &self,
        store: &Store,
        dispatch: &NativeToolDispatch,
        stop: NativeStop,
    ) -> Result<NativeToolResult> {
        if dispatch.call().name == "shell" {
            self.shell.execute(store, dispatch, stop).await
        } else {
            self.files.execute(store, dispatch, stop).await
        }
    }
}
