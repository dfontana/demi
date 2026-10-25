//! `demi attach-exec --lock L --exit E -- argv…`: runs the interactive harness
//! inside the zmx session while holding the agent's `shim.lock` (DESIGN §8).
//! The RPC shim holds the same lock, so only one writer can run; the kernel
//! drops it if this process dies. On the child's exit, the receipt
//! `{"code":…,"signal":…}` is written atomically to E.
//!
//! The child runs in the foreground, in this process group, with default
//! signal dispositions; this process ignores SIGINT, SIGQUIT and SIGHUP while
//! it waits, so it outlives the child to write the receipt.

use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Command;

use nix::fcntl::{Flock, FlockArg};
use nix::sys::signal::{SigHandler, Signal, signal};

const SIGNALS: [Signal; 3] = [Signal::SIGINT, Signal::SIGQUIT, Signal::SIGHUP];

/// Exit code when another writer holds the lock or the arguments are bad.
pub const REFUSED: i32 = 125;

pub fn main(args: &[String]) -> i32 {
    match run(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("demi attach-exec: {e}");
            REFUSED
        }
    }
}

fn run(args: &[String]) -> Result<i32, String> {
    let sep = args
        .iter()
        .position(|a| a == "--")
        .ok_or("missing -- argv")?;
    let opt = |k: &str| {
        args[..sep]
            .iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .ok_or(format!("missing {k}"))
    };
    let (lock, exit) = (opt("--lock")?, opt("--exit")?);
    let (program, rest) = args[sep + 1..].split_first().ok_or("empty argv")?;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock)
        .map_err(|e| format!("{lock}: {e}"))?;
    // Close-on-exec: the harness and its tools never inherit the lock.
    let _lock = Flock::lock(file, FlockArg::LockExclusiveNonblock)
        .map_err(|_| "another writer (Demi's RPC harness) holds this agent's session".to_owned())?;
    let mut cmd = Command::new(program);
    cmd.args(rest);
    // SAFETY: signal(SIG_DFL) is async-signal-safe.
    #[allow(unsafe_code)]
    unsafe {
        cmd.pre_exec(|| {
            for s in SIGNALS {
                signal(s, SigHandler::SigDfl).map_err(std::io::Error::from)?;
            }
            Ok(())
        });
    }
    // Ignore before spawn, so a foreground-group signal cannot kill the
    // helper between spawning the child and installing its dispositions.
    // Keep ignoring through the receipt write as well as the wait.
    // SAFETY: SIG_IGN, and later the previous dispositions, install no new handler code.
    #[allow(unsafe_code)]
    let old: Vec<_> = SIGNALS
        .iter()
        .map(|&s| unsafe { signal(s, SigHandler::SigIgn) }.unwrap_or(SigHandler::SigDfl))
        .collect();
    let result = (|| {
        let mut child = cmd.spawn().map_err(|e| format!("run {program}: {e}"))?;
        let status = child.wait().map_err(|e| format!("wait: {e}"))?;
        let sig = status
            .signal()
            .and_then(|s| Signal::try_from(s).ok())
            .map(Signal::as_str);
        let receipt = serde_json::json!({"code": status.code(), "signal": sig});
        let tmp = format!("{exit}.tmp");
        std::fs::write(&tmp, format!("{receipt}\n"))
            .and_then(|()| std::fs::rename(&tmp, exit))
            .map_err(|e| format!("exit receipt {exit}: {e}"))?;
        Ok(status.code().unwrap_or(128 + status.signal().unwrap_or(0)))
    })();
    for (&s, h) in SIGNALS.iter().zip(old) {
        #[allow(unsafe_code)]
        let _ = unsafe { signal(s, h) };
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(dir: &std::path::Path, argv: &[&str]) -> Vec<String> {
        let mut a = vec![
            "--lock".into(),
            dir.join("shim.lock").to_string_lossy().into_owned(),
            "--exit".into(),
            dir.join("receipt").to_string_lossy().into_owned(),
            "--".into(),
        ];
        a.extend(argv.iter().map(|s| s.to_string()));
        a
    }

    #[test]
    fn writes_the_receipt_and_refuses_a_held_lock() {
        let dir = tempfile::tempdir().unwrap();
        // Like the old `sh` wrapper's background job, start with SIGINT
        // ignored: the child must still get the default disposition.
        #[allow(unsafe_code)]
        let old = unsafe { signal(Signal::SIGINT, SigHandler::SigIgn) }.unwrap();
        let code = main(&args(dir.path(), &["sh", "-c", "kill -INT $$; exit 7"]));
        #[allow(unsafe_code)]
        unsafe { signal(Signal::SIGINT, old) }.unwrap();
        assert_eq!(code, 128 + 2);
        let receipt = std::fs::read_to_string(dir.path().join("receipt")).unwrap();
        assert_eq!(receipt, "{\"code\":null,\"signal\":\"SIGINT\"}\n");

        assert_eq!(main(&args(dir.path(), &["sh", "-c", "exit 3"])), 3);
        let held = OpenOptions::new()
            .write(true)
            .open(dir.path().join("shim.lock"))
            .unwrap();
        let _held = Flock::lock(held, FlockArg::LockExclusiveNonblock).unwrap();
        std::fs::remove_file(dir.path().join("receipt")).unwrap();
        assert_eq!(main(&args(dir.path(), &["true"])), REFUSED);
        assert!(!dir.path().join("receipt").exists());
    }
}
