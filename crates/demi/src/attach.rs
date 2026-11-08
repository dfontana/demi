//! Shared CLI/TUI implementation of the attach lease handoff.

use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use crate::Client;
use crate::client::CallError;
use demi_daemon::paths::Paths;
use demi_daemon::util::Result;
use demi_protocol::{
    agent::{AgentRow, Lifecycle, RunStatus},
    attach::{AttachResult, AttachStatus, LeaseState},
    daemon::RpcError,
    ids::AgentId,
};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

/// Begin an attach lease, run the daemon-provided argv directly with inherited
/// terminal stdio, and notify the daemon when the foreground client returns.
/// `attach.end` is deliberately not a release: a detached zmx session keeps
/// its writer lease until the daemon observes the interactive process exit.
///
/// A signal never leaves a hidden attached Pi: Ctrl+C, SIGHUP or SIGTERM
/// during the wait cancels the handoff; once it is too late to cancel,
/// Ctrl+C attaches the owner anyway. SIGINT only sets a flag in this
/// process until the zmx client returns (the client itself gets the default
/// disposition at exec), so `attach.end` always runs.
pub(crate) fn run(paths: &Paths, mut client: Client, agent: &AgentRow, force: bool) -> Result<()> {
    let id = &agent.id;
    SIGNALLED.store(0, Ordering::SeqCst);
    let sigint = Flagged::install(&[Signal::SIGINT])?;
    if !force && let Some(line) = waiting_line(&mut client, agent) {
        eprintln!("{line}");
    }
    let (mut client, (lease_id, result)) = {
        // The terminal can't take the client after these; only cancel.
        let _hangup = Flagged::install(&[Signal::SIGHUP, Signal::SIGTERM])?;
        begin_or_cancel(paths, client, agent, force)?
    };
    // Keep the end notification on every path after begin returned a lease,
    // including an invalid result, an unlaunchable command, or a nonzero exit.
    let command = result.and_then(|result| execute(&result));
    drop(sigint);
    let (status, command) = conclude(command, end(&mut client, id, &lease_id))?;
    outln!(
        "{}",
        describe(&status, &format!("run `demi attach {id}` to reconnect"))
    );
    if let Some(detail) = &status.notice {
        outln!("Demi: {detail}");
    }
    command
}

/// What the CLI says before `attach.begin`, if it will wait for the agent.
fn waiting_line(client: &mut Client, agent: &AgentRow) -> Option<String> {
    let name = &agent.name;
    if agent.lifecycle != Lifecycle::Running {
        return None;
    }
    // An attach already pending: begin refuses at once, so nothing waits.
    let pending = client
        .attach_status(&agent.id)
        .ok()
        .flatten()
        .is_some_and(|s| matches!(s.state, LeaseState::Releasing | LeaseState::Resuming));
    match agent.status {
        _ if pending => None,
        RunStatus::Idle | RunStatus::Starting => None,
        RunStatus::WaitingInput => Some(format!(
            "{name} is waiting on an open question; attaching once it is answered (`demi inbox`, `demi answer`, or the TUI) and the turn finishes (Ctrl+C to cancel; --force interrupts instead)"
        )),
        _ => Some(format!(
            "waiting for {name}'s turn to finish before attaching (Ctrl+C to cancel; --force interrupts instead)"
        )),
    }
}

/// The last signal received while flagged, or 0.
static SIGNALLED: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(signal: std::ffi::c_int) {
    SIGNALLED.store(signal, Ordering::SeqCst);
}

/// Signals that only set `SIGNALLED` until dropped. A handled (not ignored)
/// disposition resets to the default in an exec'd child.
struct Flagged(Vec<(Signal, SigAction)>);

impl Flagged {
    fn install(signals: &[Signal]) -> Result<Flagged> {
        let handler = SigAction::new(
            SigHandler::Handler(on_signal),
            SaFlags::SA_RESTART,
            SigSet::empty(),
        );
        let mut saved = Flagged(Vec::new());
        for &signal in signals {
            // SAFETY: the handler only stores to an atomic.
            #[allow(unsafe_code)]
            let previous = unsafe { sigaction(signal, &handler) }
                .map_err(|e| format!("install {signal} handler: {e}"))?;
            saved.0.push((signal, previous));
        }
        Ok(saved)
    }
}

impl Drop for Flagged {
    fn drop(&mut self) {
        for (signal, previous) in &self.0 {
            // SAFETY: restores the disposition saved at install.
            #[allow(unsafe_code)]
            let _ = unsafe { sigaction(*signal, previous) };
        }
    }
}

/// `attach.begin`, which may wait for a turn to settle. A signal meanwhile
/// cancels the pending handoff (`attach.release`). If the handoff is already
/// under way, Ctrl+C keeps waiting and attaches; a hangup or SIGTERM exits
/// with the way back.
fn begin_or_cancel(
    paths: &Paths,
    mut client: Client,
    agent: &AgentRow,
    force: bool,
) -> Result<(Client, (String, Result<AttachResult>))> {
    let (tx, rx) = mpsc::channel();
    let id = agent.id.clone();
    std::thread::spawn(move || {
        let begun = begin(&mut client, &id, force);
        let _ = tx.send((client, begun));
    });
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok((client, begun)) => return begun.map(|begun| (client, begun)),
            Err(RecvTimeoutError::Disconnected) => return Err("attach.begin did not return".into()),
            Err(RecvTimeoutError::Timeout) => {}
        }
        let signal = SIGNALLED.load(Ordering::SeqCst);
        if signal == 0 {
            continue;
        }
        let interrupt = signal == Signal::SIGINT as i32;
        let name = &agent.name;
        match cancel(paths, agent) {
            Cancel::Done(message) => return Err(message),
            // Begin has not reached demid yet: try again on the next tick.
            Cancel::NotYet => continue,
            Cancel::TooLate if interrupt => eprintln!("too late to cancel; attaching now"),
            Cancel::TooLate => {
                return Err(format!(
                    "too late to cancel the attach; run `demi attach {name}` to reach it"
                ));
            }
            Cancel::Failed(e) if interrupt => {
                eprintln!("could not cancel the attach: {e}; still waiting (Ctrl+C to try again)");
            }
            Cancel::Failed(e) => {
                return Err(format!(
                    "could not cancel the attach: {e}; run `demi attach {name}` or `demi attach --release {name}` once demid answers"
                ));
            }
        }
        // Each later signal tries again.
        SIGNALLED.store(0, Ordering::SeqCst);
    }
}

enum Cancel {
    Done(String),
    /// No lease yet: our begin is still on its way.
    NotYet,
    /// demid refused: the handoff is already under way.
    TooLate,
    /// demid could not be reached or answered something else.
    Failed(String),
}

fn cancel(paths: &Paths, agent: &AgentRow) -> Cancel {
    let mut c = match Client::connect(paths) {
        Ok(c) => c,
        Err(e) => return Cancel::Failed(e),
    };
    match c.attach_release(&agent.id) {
        Ok(_) => {}
        Err(error) => return classify(error),
    }
    let now = crate::resolve(&mut c, &agent.id.0)
        .map_or_else(|_| "back".to_owned(), |r| crate::lifecycle(&r.lifecycle));
    Cancel::Done(format!(
        "attach cancelled; {} is {now} under Demi",
        agent.name
    ))
}

/// `attach.release`'s typed refusals. The message fallback is limited to the
/// generic protocol-4 refusal emitted by daemons predating the dedicated codes.
fn classify(error: CallError) -> Cancel {
    match error.code() {
        Some(RpcError::ATTACH_NO_ACTIVE_LEASE) => Cancel::NotYet,
        Some(
            RpcError::ATTACH_TOO_LATE
            | RpcError::ATTACH_SESSION_LOCKED
            | RpcError::ATTACH_ZMX_SESSION_LIVE,
        ) => Cancel::TooLate,
        Some(RpcError::REFUSED) => classify_legacy_refusal(error.message_text())
            .unwrap_or_else(|| Cancel::Failed(error.to_string())),
        _ => Cancel::Failed(error.to_string()),
    }
}

fn classify_legacy_refusal(message: &str) -> Option<Cancel> {
    if message == "no active attach lease" {
        Some(Cancel::NotYet)
    } else if message.starts_with("too late to cancel:")
        || message.starts_with("a harness still holds the agent's session lock;")
        || (message.starts_with("zmx session ")
            && message.ends_with(" is live; attach and quit Pi first"))
    {
        Some(Cancel::TooLate)
    } else {
        None
    }
}

/// The TUI's attach: its own connection and thread, so the TUI keeps polling
/// (and can interrupt the turn) while `attach.begin` waits.
pub(crate) struct TuiAttach {
    paths: Paths,
    id: AgentId,
    lease: Option<(Client, String)>,
}

impl TuiAttach {
    pub(crate) fn new(paths: Paths, id: AgentId) -> Self {
        Self {
            paths,
            id,
            lease: None,
        }
    }
}

impl demi_tui::ActionJob for TuiAttach {
    fn prepare(&mut self) -> Result<demi_tui::ForegroundAction> {
        let mut client = Client::connect(&self.paths)?;
        let (lease_id, result) = begin(&mut client, &self.id, false)?;
        self.lease = Some((client, lease_id));
        match result {
            Ok(result) => Ok(Box::new(move || execute(&result))),
            Err(error) => Err(self.finish(Err(error)).err().unwrap_or_default()),
        }
    }

    fn finish(&mut self, command: Result<()>) -> Result<String> {
        let Some((client, lease_id)) = &mut self.lease else {
            return command.map(|()| String::new());
        };
        let end = end(client, &self.id, lease_id);
        let (status, command) = conclude(command, end)?;
        let mut message = describe(&status, "press space a to reconnect");
        if let Some(detail) = &status.notice {
            message = format!("{message} Demi: {detail}");
        }
        command
            .map(|()| message.clone())
            .map_err(|error| format!("{error}; {message}"))
    }
}

/// The lease id, and the parsed result (whose failure still needs `end`).
fn begin(client: &mut Client, id: &AgentId, force: bool) -> Result<(String, Result<AttachResult>)> {
    let begin = client.attach_begin(id, force)?;
    let lease_id = begin
        .get("leaseId")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "attach.begin response did not include a leaseId".to_owned())?;
    let result = serde_json::from_value::<AttachResult>(begin)
        .map_err(|error| format!("invalid attach.begin response: {error}"));
    Ok((lease_id, result))
}

fn end(client: &mut Client, id: &AgentId, lease_id: &str) -> Result<AttachStatus> {
    client.attach_end(id, lease_id)
}

/// The detach status with the command's own result; Err if `end` failed.
fn conclude(command: Result<()>, end: Result<AttachStatus>) -> Result<(AttachStatus, Result<()>)> {
    match (command, end) {
        (command, Ok(status)) => Ok((status, command)),
        (Ok(()), Err(end_error)) => Err(format!(
            "attach command returned, but attach.end could not confirm the lease: {end_error}"
        )),
        (Err(command_error), Err(end_error)) => Err(format!(
            "{command_error}; attach.end also failed: {end_error}"
        )),
    }
}

fn execute(result: &AttachResult) -> Result<()> {
    let (program, args) = result
        .argv
        .split_first()
        .filter(|(program, _)| !program.is_empty())
        .ok_or_else(|| "attach.begin returned an empty command argv".to_owned())?;

    // Do not shell-join this argv: zmx command prefixes may themselves contain
    // multiple arguments, including whitespace or shell metacharacters.
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&result.cwd)
        .envs(&result.env);
    for key in &result.unset_env {
        command.env_remove(key);
    }
    let status = command
        .status()
        .map_err(|error| format!("run attach command {program}: {error}"))?;
    if !status.success() {
        return Err(format!("attach command {program} exited with {status}"));
    }
    Ok(())
}

fn describe(status: &AttachStatus, reconnect: &str) -> String {
    match status.state {
        LeaseState::Releasing => format!(
            "Attach handoff for {} is still releasing; the lease remains with Demi.",
            status.zmx_session
        ),
        LeaseState::Attached => format!(
            "Attach client returned; lease retained for {}. Detach with Ctrl-\\ to return here; {reconnect}.",
            status.zmx_session
        ),
        LeaseState::Resuming => format!(
            "Interactive session returned; lease returned to Demi, which is resuming {}.",
            status.zmx_session
        ),
        LeaseState::Completed => format!(
            "Interactive session returned; {} is back under Demi control.",
            status.zmx_session
        ),
        LeaseState::Failed => format!(
            "Attach lease for {} failed; Demi has not resumed the agent automatically.",
            status.zmx_session
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_release_codes_classify_outcomes_without_message_matching() {
        assert!(matches!(
            classify(CallError::rpc(
                RpcError::ATTACH_NO_ACTIVE_LEASE,
                "unrelated wording"
            )),
            Cancel::NotYet
        ));
        for code in [
            RpcError::ATTACH_TOO_LATE,
            RpcError::ATTACH_SESSION_LOCKED,
            RpcError::ATTACH_ZMX_SESSION_LIVE,
        ] {
            assert!(matches!(
                classify(CallError::rpc(code, "unrelated wording")),
                Cancel::TooLate
            ));
        }
        assert!(matches!(
            classify(CallError::rpc(RpcError::REFUSED, "some other refusal")),
            Cancel::Failed(_)
        ));
    }

    #[test]
    fn generic_protocol4_attach_refusals_remain_compatible() {
        // Older v4 daemons used the generic refusal code; limit the fallback
        // to their stable message forms rather than parsing arbitrary errors.
        for refusal in [
            "too late to cancel: the turn settled and the handoff is under way",
            "a harness still holds the agent's session lock; if Pi is attached, quit it from `demi attach agent`, otherwise the handoff is still finishing: retry in a moment",
            "zmx session demi-X-Y is live; attach and quit Pi first",
        ] {
            assert!(
                matches!(
                    classify(CallError::rpc(RpcError::REFUSED, refusal)),
                    Cancel::TooLate
                ),
                "{refusal}"
            );
        }
        assert!(matches!(
            classify(CallError::rpc(RpcError::REFUSED, "no active attach lease")),
            Cancel::NotYet
        ));
        for other in [
            "demid closed the connection",
            "demid is not running",
            "agent task ended",
        ] {
            assert!(matches!(
                classify(CallError::message(other)),
                Cancel::Failed(_)
            ));
        }
    }
}
