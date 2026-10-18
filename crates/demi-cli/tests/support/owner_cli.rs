//! Shared accepted owner-command test handoff: bounded reaping and concurrent drains.
use demi_core::Store;
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
const WAIT: Duration = Duration::from_secs(8);

pub(crate) async fn open(db: &Path) -> Store {
    let deadline = Instant::now() + WAIT;
    loop {
        match Store::open(db).await {
            Ok(store) => return store,
            Err(error)
                if matches!(
                    error.downcast_ref::<std::fs::TryLockError>(),
                    Some(std::fs::TryLockError::WouldBlock)
                ) && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(2)).await
            }
            Err(error) => panic!("fixture Store open: {error:#}"),
        }
    }
}
pub(crate) fn wait_unlocked(db: &Path) {
    let mut name = db.as_os_str().to_os_string();
    name.push(".lock");
    let file = File::options().read(true).write(true).open(name).unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return,
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(error) => panic!("fixture worker close: {error}"),
        }
    }
}
pub(crate) struct KillOnDrop(pub(crate) Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub(crate) fn drain(pipe: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.take(128 * 1024 + 1).read_to_end(&mut bytes).unwrap();
        bytes
    })
}
pub(crate) struct Running {
    child: KillOnDrop,
    stdout: thread::JoinHandle<Vec<u8>>,
    stderr: thread::JoinHandle<Vec<u8>>,
}
impl Running {
    pub(crate) fn spawn(command: Command, input: &[u8]) -> Self {
        Self::spawn_with_stdout(command, input, Stdio::piped())
    }
    pub(crate) fn spawn_with_stdout(mut command: Command, input: &[u8], stdout: Stdio) -> Self {
        let mut child = KillOnDrop(
            command
                .stdin(Stdio::piped())
                .stdout(stdout)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdout = match child.0.stdout.take() {
            Some(pipe) => drain(pipe),
            None => drain(std::io::empty()),
        };
        let stderr = drain(child.0.stderr.take().unwrap());
        child.0.stdin.take().unwrap().write_all(input).unwrap();
        Self {
            child,
            stdout,
            stderr,
        }
    }
    pub(crate) fn from_parts(
        child: KillOnDrop,
        stdout: thread::JoinHandle<Vec<u8>>,
        stderr: thread::JoinHandle<Vec<u8>>,
    ) -> Self {
        Self {
            child,
            stdout,
            stderr,
        }
    }
    pub(crate) fn id(&self) -> u32 {
        self.child.0.id()
    }
    pub(crate) fn finish(mut self) -> Output {
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = self.child.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "fixture subprocess timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let output = Output {
            status,
            stdout: self.stdout.join().unwrap(),
            stderr: self.stderr.join().unwrap(),
        };
        assert!(output.stdout.len() + output.stderr.len() <= 128 * 1024);
        output
    }
    pub(crate) fn sigkill(mut self, barrier: &Path) {
        let deadline = Instant::now() + WAIT;
        while !barrier.exists() {
            assert!(
                self.child.0.try_wait().unwrap().is_none(),
                "helper exited before barrier"
            );
            assert!(Instant::now() < deadline, "helper barrier timed out");
            thread::sleep(Duration::from_millis(2));
        }
        self.child.0.kill().unwrap();
        let output = self.finish();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(output.status.signal(), Some(9));
        assert!(output.stderr.is_empty());
    }
}
pub(crate) fn run(command: Command, input: &[u8]) -> Output {
    Running::spawn(command, input).finish()
}
pub(crate) fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
