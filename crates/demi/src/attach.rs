//! Shared CLI/TUI implementation of the attach lease handoff.

use std::process::Command;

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
    let begin = client.attach_begin(id, force)?;
    let lease_id = begin
        .get("leaseId")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "attach.begin response did not include a leaseId".to_owned())?;

    // Keep the end notification on every path after begin returned a lease,
    // including an invalid result, an unlaunchable command, or a nonzero exit.
    let command_result = match serde_json::from_value::<AttachResult>(begin) {
        Ok(result) => execute(&result),
        Err(error) => Err(format!("invalid attach.begin response: {error}")),
    };
    let end_result = client.attach_end(id, &lease_id).and_then(|value| {
        serde_json::from_value::<AttachStatus>(value)
            .map_err(|error| format!("invalid attach.end response: {error}"))
    });

    match (command_result, end_result) {
        (Ok(()), Ok(status)) => {
            report(id, &status);
            Ok(())
        }
        (Err(command_error), Ok(status)) => {
            report(id, &status);
            Err(command_error)
        }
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

fn report(id: &AgentId, status: &AttachStatus) {
    let notice = match status.state {
        LeaseState::Releasing => format!(
            "Attach handoff for {} is still releasing; the lease remains with Demi.",
            status.zmx_session
        ),
        LeaseState::Attached => format!(
            "Attach client returned; lease retained for {}. Detach with Ctrl-\\ to return here; run `demi attach {id}` to reconnect.",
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
    };
    println!("{notice}");
    if let Some(detail) = &status.notice {
        println!("Demi: {detail}");
    }
}
