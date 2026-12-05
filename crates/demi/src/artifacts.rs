//! Inspect and remove hosted artifacts through the daemon.

use std::ffi::OsStr;
use std::path::Path;

use clap::{Args, Subcommand};
use demi_daemon::{paths::Paths, util::Result};
use demi_protocol::artifact::{
    ArtifactListParams, ArtifactReceipt, ArtifactRemoveParams, ArtifactStatus,
};
use demi_protocol::{env, ids::AgentId};

use super::{Client, commands::print_json};

#[derive(Args)]
pub(super) struct ArtifactArgs {
    #[command(subcommand)]
    action: ArtifactAction,
}

#[derive(Subcommand)]
enum ArtifactAction {
    /// List current publications and, for the owner, the catalog link.
    Ls {
        /// Restrict the list to this exact agent ID.
        #[arg(long, value_name = "ID")]
        creator: Option<String>,
        /// Print the full response as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a publication by logical key.
    Remove {
        /// Exact agent ID (required for owner connections).
        #[arg(long, value_name = "ID")]
        creator: Option<String>,
        key: String,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

pub(super) fn run(paths: &Paths, args: ArtifactArgs) -> Result<()> {
    let agent = std::env::var_os(env::AGENT_ID);
    let socket = std::env::var_os(env::SOCKET);
    let caller = caller_for_socket(agent.as_deref(), socket.as_deref(), &paths.socket())?;
    if matches!(&args.action, ArtifactAction::Remove { creator: None, .. }) && caller.is_none() {
        return Err("artifact remove requires --creator ID on an owner connection".into());
    }
    let mut c = Client::connect_cli_as(paths, caller)?;
    match args.action {
        ArtifactAction::Ls { creator, json } => {
            let result = c.artifacts_list(ArtifactListParams {
                creator: creator.map(AgentId),
            })?;
            if json {
                return print_json(&result);
            }
            match result.status {
                ArtifactStatus::Off => outln!("Artifact hosting is off."),
                ArtifactStatus::Unavailable => outln!("Artifact viewer is unavailable."),
                ArtifactStatus::Ready => {}
            }
            if let Some(url) = result.catalog_url {
                outln!("Catalog: {url}");
            }
            if result.receipts.is_empty() {
                outln!("(no published artifacts)");
            }
            for receipt in result.receipts {
                print_receipt(&receipt);
            }
        }
        ArtifactAction::Remove { creator, key, json } => {
            let result = c.artifacts_remove(ArtifactRemoveParams {
                creator: creator.map(AgentId),
                key,
            })?;
            if json {
                return print_json(&result);
            }
            if result.removed {
                outln!("Artifact removed.");
            } else {
                outln!("No such artifact.");
            }
        }
    }
    Ok(())
}

fn caller_for_socket(
    agent: Option<&OsStr>,
    inherited_socket: Option<&OsStr>,
    actual_socket: &Path,
) -> Result<Option<AgentId>> {
    let Some(agent) = agent else { return Ok(None) };
    let id = agent
        .to_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| format!("invalid {} for artifact connection", env::AGENT_ID))?;
    // Never fall back to owner scope from an ambiguous agent environment.
    if inherited_socket != Some(actual_socket.as_os_str()) {
        return Err(format!("{} does not match this Demi daemon", env::SOCKET));
    }
    Ok(Some(AgentId(id.to_owned())))
}

fn print_receipt(receipt: &ArtifactReceipt) {
    outln!(
        "{}/{}  {}  {}",
        receipt.creator.0.escape_debug(),
        receipt.key.escape_debug(),
        receipt.title.escape_debug(),
        receipt.url.as_deref().unwrap_or("(no viewer link)")
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Cmd, DataAction};
    use clap::Parser;

    #[test]
    fn artifacts_parse_creator_and_json_flags() {
        let cli = Cli::try_parse_from([
            "demi",
            "data",
            "artifacts",
            "ls",
            "--creator",
            "agent",
            "--json",
        ])
        .unwrap();
        assert!(
            matches!(cli.cmd, Some(Cmd::Data(DataAction::Artifacts(ArtifactArgs {
            action: ArtifactAction::Ls { creator: Some(creator), json: true },
        }))) if creator == "agent")
        );
        let cli = Cli::try_parse_from([
            "demi",
            "data",
            "artifacts",
            "remove",
            "--creator",
            "agent",
            "report",
        ])
        .unwrap();
        assert!(
            matches!(cli.cmd, Some(Cmd::Data(DataAction::Artifacts(ArtifactArgs {
            action: ArtifactAction::Remove { creator: Some(creator), key, json: false },
        }))) if creator == "agent" && key == "report")
        );
        assert!(Cli::try_parse_from(["demi", "data", "artifacts", "publish", "report"]).is_err());
    }

    #[test]
    fn artifact_agent_connection_cannot_fall_back_to_owner() {
        let socket = Path::new("/test/demid.sock");
        assert_eq!(caller_for_socket(None, None, socket).unwrap(), None);
        let id = Some(OsStr::new("agent"));
        assert_eq!(
            caller_for_socket(id, Some(socket.as_os_str()), socket).unwrap(),
            Some(AgentId("agent".into()))
        );
        assert!(caller_for_socket(id, None, socket).is_err());
        assert!(caller_for_socket(id, Some(OsStr::new("/other/demid.sock")), socket).is_err());
        assert!(caller_for_socket(Some(OsStr::new("")), Some(socket.as_os_str()), socket).is_err());
    }
}
