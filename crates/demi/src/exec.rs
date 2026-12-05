//! Private zmx command: `demi attach-exec --lock L --exit E --authority A -- argv…`.
//! Under the agent's `shim.lock`, consume one generation of authority and
//! durably record that Pi may start, then hold the flock until reaped. The
//! flock is close-on-exec; durable proof, not flock availability, tells a
//! replacement writer whether a killed helper could have left Pi alive.
//!
//! Pi inherits the zmx foreground process group and terminal FDs. Restore
//! default terminal signals in Pi; the helper ignores them until it has
//! waited and committed proof.

use demi_daemon::writer::{self, Proof};
use demi_protocol::attach::{
    ATTACH_EXEC_EXIT_FLAG, ATTACH_EXEC_LOCK_FLAG, ATTACH_EXEC_SEPARATOR, ExitReceipt,
};
use nix::sys::signal::{SigHandler, SigSet, SigmaskHow, Signal, signal, sigprocmask};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::Command;

const SIGNALS: [Signal; 3] = [Signal::SIGINT, Signal::SIGQUIT, Signal::SIGHUP];
const AUTHORITY_FLAG: &str = "--authority";
const REFUSED: i32 = 125;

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
        .position(|a| a == ATTACH_EXEC_SEPARATOR)
        .ok_or_else(|| format!("missing {ATTACH_EXEC_SEPARATOR} argv"))?;
    let (pairs, _) = args[..sep].as_chunks::<2>();
    let opt = |k: &str| {
        pairs
            .iter()
            .find(|[key, _]| key == k)
            .map(|[_, value]| Path::new(value))
            .ok_or(format!("missing {k}"))
    };
    let (lock, exit, authority) = (
        opt(ATTACH_EXEC_LOCK_FLAG)?,
        opt(ATTACH_EXEC_EXIT_FLAG)?,
        opt(AUTHORITY_FLAG)?,
    );
    let dir = lock.parent().ok_or("missing agent directory")?;
    let token = exit
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("attach."))
        .and_then(|name| name.strip_suffix(".exit"))
        .filter(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric()))
        .ok_or("invalid attach generation in exit path")?;
    if lock != writer::lock_path(dir)
        || exit.parent() != Some(dir)
        || authority != exit.with_extension("authority")
    {
        return Err("attach paths must name the same agent and generation".into());
    }
    let generation = format!("attach-{token}");
    let (program, rest) = args[sep + 1..].split_first().ok_or("empty argv")?;
    let lock = writer::acquire(dir).map_err(|e| format!("acquire session writer: {e}"))?;
    if std::fs::read(authority).ok().as_deref() != Some(b"armed\n") {
        return Err("attach generation is not authorized".into());
    }
    if writer::proof(dir, &generation)
        .map_err(|e| format!("read attach proof: {e}"))?
        .is_some()
    {
        return Err("attach generation already resolved".into());
    }

    let mut cmd = Command::new(program);
    cmd.args(rest);
    let mut unblock = SigSet::empty();
    for s in SIGNALS {
        unblock.add(s);
    }
    // SAFETY: signal and sigprocmask are async-signal-safe. Do not setsid or
    // setpgid: zmx put the helper in the PTY foreground process group.
    #[allow(unsafe_code)]
    unsafe {
        cmd.pre_exec(move || {
            for s in SIGNALS {
                signal(s, SigHandler::SigDfl).map_err(std::io::Error::from)?;
            }
            sigprocmask(SigmaskHow::SIG_UNBLOCK, Some(&unblock), None).map_err(std::io::Error::from)
        });
    }
    let mut signals = IgnoreSignals(Vec::with_capacity(SIGNALS.len()));
    for s in SIGNALS {
        // SAFETY: SIG_IGN installs no new handler code.
        #[allow(unsafe_code)]
        let previous =
            unsafe { signal(s, SigHandler::SigIgn) }.map_err(|e| format!("ignore {s}: {e}"))?;
        signals.0.push((s, previous));
    }

    // The supervisor can die at any point between arm and resolve. An absent
    // child exit receipt is never evidence of no spawn in this interval.
    writer::arm(&lock, dir, &generation).map_err(|e| format!("record attach may-start: {e}"))?;
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            // Rust's spawn error means no child was returned: any subprocess
            // that failed pre-exec/exec is already reaped by std.
            writer::resolve(&lock, dir, &generation, Proof::NoSpawn)
                .map_err(|proof| format!("run {program}: {e}; record no-spawn proof: {proof}"))?;
            return Err(format!("run {program}: {e}"));
        }
    };
    let status = child.wait().map_err(|e| format!("wait: {e}"))?;
    let sig = status
        .signal()
        .and_then(|s| Signal::try_from(s).ok())
        .map(Signal::as_str);
    let receipt = ExitReceipt::new(status.code(), sig.map(str::to_owned));
    let details = (|| {
        let receipt = serde_json::to_string(&receipt).map_err(|e| format!("exit receipt: {e}"))?;
        writer::write_atomic(exit, format!("{receipt}\n").as_bytes())
            .map_err(|e| format!("exit receipt {}: {e}", exit.display()))
    })();
    writer::resolve(&lock, dir, &generation, Proof::Reaped)
        .map_err(|e| format!("record reaped proof: {e}"))?;
    details?;
    Ok(status.code().unwrap_or(128 + status.signal().unwrap_or(0)))
}

struct IgnoreSignals(Vec<(Signal, SigHandler)>);

impl Drop for IgnoreSignals {
    fn drop(&mut self) {
        for &(s, h) in self.0.iter().rev() {
            // SAFETY: restore a disposition returned by signal for this signal.
            #[allow(unsafe_code)]
            let _ = unsafe { signal(s, h) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::Mutex};

    // The real helper is a dedicated process; unit invocations share signal
    // dispositions within the test process.
    static SIGNAL_TESTS: Mutex<()> = Mutex::new(());
    const GENERATION: &str = "attach-test";

    fn authorize(dir: &Path) {
        fs::write(dir.join("attach.test.authority"), b"armed\n").unwrap();
    }

    fn args(dir: &Path, argv: &[&str]) -> Vec<String> {
        let mut a = vec![
            ATTACH_EXEC_LOCK_FLAG.into(),
            writer::lock_path(dir).to_string_lossy().into_owned(),
            ATTACH_EXEC_EXIT_FLAG.into(),
            dir.join("attach.test.exit").to_string_lossy().into_owned(),
            AUTHORITY_FLAG.into(),
            dir.join("attach.test.authority")
                .to_string_lossy()
                .into_owned(),
            ATTACH_EXEC_SEPARATOR.into(),
        ];
        a.extend(argv.iter().map(|s| s.to_string()));
        a
    }

    #[test]
    fn writes_exit_details_and_reaped_proof_after_terminal_signal() {
        let _serial = SIGNAL_TESTS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        authorize(dir.path());
        // A launcher may both ignore and block terminal signals.
        #[allow(unsafe_code)]
        let old = unsafe { signal(Signal::SIGINT, SigHandler::SigIgn) }.unwrap();
        let mut blocked = SigSet::empty();
        blocked.add(Signal::SIGINT);
        let old_mask = blocked.thread_swap_mask(SigmaskHow::SIG_BLOCK).unwrap();
        let code = main(&args(dir.path(), &["sh", "-c", "kill -INT $$; exit 7"]));
        old_mask.thread_set_mask().unwrap();
        #[allow(unsafe_code)]
        unsafe { signal(Signal::SIGINT, old) }.unwrap();
        assert_eq!(code, 128 + 2);
        let receipt = fs::read_to_string(dir.path().join("attach.test.exit")).unwrap();
        assert_eq!(receipt, "{\"code\":null,\"signal\":\"SIGINT\"}\n");
        assert!(matches!(
            writer::proof(dir.path(), GENERATION),
            Ok(Some(Proof::Reaped))
        ));
        // Even if zmx invokes exactly the same argv again before revocation,
        // an already spent generation cannot start Pi twice.
        assert_eq!(main(&args(dir.path(), &["true"])), REFUSED);
        assert_eq!(
            fs::read_to_string(dir.path().join("attach.test.exit")).unwrap(),
            receipt
        );
    }

    #[test]
    fn refuses_held_lock_and_late_start_after_revocation() {
        let _serial = SIGNAL_TESTS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        authorize(dir.path());
        let held = writer::acquire(dir.path()).unwrap();
        assert_eq!(main(&args(dir.path(), &["true"])), REFUSED);
        fs::write(
            dir.path().join("attach.test.authority"),
            b"revoked_no_spawn\n",
        )
        .unwrap();
        drop(held);
        assert_eq!(main(&args(dir.path(), &["true"])), REFUSED);
        assert!(!dir.path().join("attach.test.exit").exists());
        assert!(matches!(writer::proof(dir.path(), GENERATION), Ok(None)));
    }

    #[test]
    fn spawn_failure_resolves_generation_with_no_spawn_proof() {
        let _serial = SIGNAL_TESTS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        authorize(dir.path());
        let nonexistent = dir.path().join("missing-program");
        assert_eq!(
            main(&args(dir.path(), &[nonexistent.to_str().unwrap()])),
            REFUSED
        );
        assert!(!dir.path().join("attach.test.exit").exists());
        assert!(matches!(
            writer::proof(dir.path(), GENERATION),
            Ok(Some(Proof::NoSpawn))
        ));
        assert!(writer::acquire(dir.path()).is_ok());
    }

    #[test]
    fn flags_after_the_separator_belong_to_the_child() {
        let _serial = SIGNAL_TESTS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        authorize(dir.path());
        assert_eq!(
            main(&args(
                dir.path(),
                &["sh", "-c", "test \"$1\" = --lock", "child", "--lock"],
            )),
            0
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("attach.test.exit")).unwrap(),
            "{\"code\":0,\"signal\":null}\n"
        );
    }
}
