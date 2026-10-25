//! Shared CLI/TUI implementation of the attach lease handoff.

use std::process::Command;

use demi_daemon::paths::Paths;
use demi_daemon::util::Result;
use demi_protocol::{
    attach::{AttachResult, AttachStatus, LeaseState},
    ids::AgentId,
};

use crate::Client;

/// Begin an attach lease, run the daemon-provided argv directly with inherited
/// terminal stdio, and notify the daemon when the foreground client returns.
/// `attach.end` is deliberately not a release: a detached zmx session keeps
/// its writer lease until the daemon observes the interactive process exit.
pub(crate) fn run(client: &mut Client, id: &AgentId, force: bool) -> Result<()> {
    let (lease_id, result) = begin(client, id, force)?;
    // Keep the end notification on every path after begin returned a lease,
    // including an invalid result, an unlaunchable command, or a nonzero exit.
    let command = result.and_then(|result| execute(&result));
    let (status, command) = conclude(command, end(client, id, &lease_id))?;
    println!(
        "{}",
        describe(&status, &format!("run `demi attach {id}` to reconnect"))
    );
    if let Some(detail) = &status.notice {
        println!("Demi: {detail}");
    }
    command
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
    client.attach_end(id, lease_id).and_then(|value| {
        serde_json::from_value::<AttachStatus>(value)
            .map_err(|error| format!("invalid attach.end response: {error}"))
    })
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
