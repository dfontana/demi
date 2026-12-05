//! Infrastructure checks from the caller's environment. No startup path, database or inventory.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;

use demi_daemon::config;
use demi_daemon::paths::Paths;
use demi_daemon::util::Result;
use demi_daemon::workspace::Jj;
use demi_protocol::env::{CommandEnv, has_command_program};
use nix::unistd::{AccessFlags, access};

use crate::client::{Client, DaemonProbe};

pub(super) fn run(paths: &Paths) -> Result<()> {
    outln!("Demi {}", env!("CARGO_PKG_VERSION"));
    outln!("Paths (caller environment; need not exist):");
    let config = config::config_path()?;
    outln!("  Config:         {config:?}");
    outln!("  SQLite:         {:?}", paths.db());
    outln!("  State root:     {:?}", paths.state);
    outln!("  Data root:      {:?}", paths.data);
    outln!("  Cache root:     {:?}", paths.cache);
    outln!("  Workspaces:     {:?}", paths.workspaces());
    outln!("  Daemon log:     {:?}", paths.daemon_log());
    outln!("  Runtime:        {:?}", paths.runtime);
    outln!("  Daemon socket:  {:?}", paths.socket());

    outln!("Runtime executables (caller config, working directory and PATH; not daemon's):");
    let path = std::env::var_os("PATH");
    let path = path.as_deref();
    outln!(
        "  Pi (core):          {}",
        prefix(config::pi_command(CommandEnv::Caller), path)
    );
    outln!(
        "  jj (workspaces):    {}",
        executable(&Jj::default().program, path)
    );
    outln!(
        "  zmx (attach):       {}",
        prefix(config::zmx_command(CommandEnv::Caller), path)
    );
    let (ntfy, review) = optional(&config, path);
    outln!("  curl (ntfy):        {ntfy}");
    outln!("  Viewer (review):    {review}");

    let status = match Client::probe(paths) {
        DaemonProbe::NoSocket => "not running (no socket at this location)",
        DaemonProbe::Unreachable => "unreachable (no valid hello reply)",
        DaemonProbe::Incompatible => "incompatible (hello protocol mismatch)",
        DaemonProbe::Reachable => "running (compatible hello)",
    };
    outln!("Daemon: {status}");
    Ok(())
}

fn optional(config: &Path, path: Option<&OsStr>) -> (&'static str, &'static str) {
    const ABSENT: &str = "not configured";
    const INVALID: &str = "invalid or unreadable config";
    let Ok(commands) = config::optional_commands(config) else {
        return (INVALID, INVALID);
    };
    let ntfy = match commands.ntfy_configured {
        Ok(true) => executable(Path::new(config::NTFY_PROGRAM), path),
        Ok(false) => ABSENT,
        Err(_) => INVALID,
    };
    let review = match commands.review {
        Ok(Some(argv)) => executable(Path::new(&argv[0]), path),
        Ok(None) => ABSENT,
        Err(_) => INVALID,
    };
    (ntfy, review)
}

fn prefix(argv: Result<Vec<String>>, path: Option<&OsStr>) -> &'static str {
    match argv {
        Ok(argv) if has_command_program(&argv) => executable(Path::new(&argv[0]), path),
        _ => "invalid command override",
    }
}

fn executable(program: &Path, path: Option<&OsStr>) -> &'static str {
    let mut found = false;
    let mut check = |candidate: &Path| match fs::metadata(candidate) {
        Ok(meta) => {
            found = true;
            meta.is_file() && access(candidate, AccessFlags::X_OK).is_ok()
        }
        Err(e) => {
            found |= e.kind() == io::ErrorKind::PermissionDenied;
            false
        }
    };
    let available = if program.as_os_str().as_encoded_bytes().contains(&b'/') {
        check(program)
    } else if let Some(path) = path {
        std::env::split_paths(path).any(|dir| check(&dir.join(program)))
    } else {
        return "not checked (PATH unset)";
    };
    if available {
        "available"
    } else if found {
        "missing (not executable or inaccessible)"
    } else {
        "missing"
    }
}
