//! Ordinary directory resolution, not confinement or inode identity pinning.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use demi_core::{native::NativeToolError, tasks::TaskExecution};

/// Check the recorded canonical target again on the actual joined I/O worker.
/// Removal, a nondirectory, or substitution with a symlink to another target fails
/// closed. Replacement by another directory at the same canonical name and races
/// after this check are not detected: this is not filesystem CAS or a sandbox.
pub(crate) fn validate(execution: &TaskExecution) -> Result<&Path, NativeToolError> {
    execution
        .validate()
        .map_err(|_| NativeToolError::InvalidArguments)?;
    let cwd = &execution.cwd;
    if fs::canonicalize(cwd).map_err(|_| NativeToolError::Unavailable)? != *cwd
        || !fs::metadata(cwd)
            .map_err(|_| NativeToolError::Unavailable)?
            .is_dir()
    {
        return Err(NativeToolError::Unavailable);
    }
    Ok(cwd)
}

fn resolve(cwd: PathBuf) -> Result<TaskExecution, NativeToolError> {
    let execution = TaskExecution { cwd };
    execution
        .validate()
        .map_err(|_| NativeToolError::InvalidArguments)?;
    let cwd = fs::canonicalize(&execution.cwd).map_err(|_| NativeToolError::Unavailable)?;
    let execution = TaskExecution { cwd };
    validate(&execution)?;
    Ok(execution)
}

struct Joined<T> {
    join: Option<thread::JoinHandle<()>>,
    receiver: mpsc::Receiver<T>,
}
impl<T> Drop for Joined<T> {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, NativeToolError> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let join = thread::Builder::new()
        .name("demi-execution-directory".into())
        .spawn(move || {
            let _ = sender.send(work());
        })
        .map_err(|_| NativeToolError::Unavailable)?;
    let worker = Joined {
        join: Some(join),
        receiver,
    };
    loop {
        match worker.receiver.try_recv() {
            Ok(result) => return Ok(result),
            Err(mpsc::TryRecvError::Disconnected) => return Err(NativeToolError::Unavailable),
            Err(mpsc::TryRecvError::Empty) => tokio::time::sleep(Duration::from_millis(2)).await,
        }
    }
}

/// Trusted startup captures the launch directory explicitly. No process cwd is
/// consulted here or at dispatch; reopening never overwrites the durable pin.
pub(crate) async fn launch(cwd: PathBuf) -> Result<TaskExecution, NativeToolError> {
    blocking(move || resolve(cwd)).await?
}

pub(crate) async fn prepare(
    requested: Option<&str>,
    inherited: &TaskExecution,
) -> Result<TaskExecution, NativeToolError> {
    let requested = requested.map(str::to_owned);
    let inherited = inherited.clone();
    blocking(move || {
        validate(&inherited)?;
        match requested {
            Some(path) => resolve(inherited.cwd.join(path)),
            None => Ok(inherited),
        }
    })
    .await?
}
