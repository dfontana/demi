//! The multicall `demi` binary (DESIGN §3): the CLI, `demi daemon`,
//! and the default terminal UI. `demi mcp` arrives in M4.

/// Command output: a closed pipe (`demi ls | head`) exits quietly.
macro_rules! outln {
    () => { $crate::write_stdout(format_args!("\n")) };
    ($($arg:tt)*) => { $crate::write_stdout(format_args!("{}\n", format_args!($($arg)*))) };
}
macro_rules! out {
    ($($arg:tt)*) => { $crate::write_stdout(format_args!($($arg)*)) };
}

mod artifacts;
mod attach;
mod client;
mod commands;
mod exec;
mod host;
mod repo_board;
mod review;

use std::path::PathBuf;
use std::time::Instant;

use clap::{Args, Parser, Subcommand};
use client::Client;
use commands::{command, lifecycle, resolve, resolve_id};
use demi_daemon::paths::Paths;
use demi_daemon::util::Result;
use demi_protocol::attach::ATTACH_EXEC_COMMAND;
use host::TuiHost;

#[derive(Parser)]
#[command(
    name = "demi",
    version,
    about = "One terminal to direct many coding agents",
    after_help = "With no command, opens the interactive TUI."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a named director thread or replace the primary session.
    Director {
        #[command(subcommand)]
        action: DirectorAction,
    },
    /// Start an agent on a task.
    Dispatch(Dispatch),
    /// List agents.
    Ls {
        /// Print the rows as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Send a message: it steers a busy agent and starts a turn on an idle one.
    Send {
        agent: String,
        /// Deliver after the current turn instead of steering it.
        #[arg(long, conflicts_with = "steer")]
        follow_up: bool,
        #[arg(long)]
        steer: bool,
        #[arg(required = true, trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// List configured models or switch to provider/model.
    Model {
        agent: String,
        model: Option<String>,
    },
    /// Park agents (end their processes to free memory), or kill them.
    Stop {
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
        #[arg(long)]
        kill: bool,
    },
    /// Relaunch stopped agents; one cut off mid-turn is told to re-check
    /// its state and continue.
    #[command(
        group = clap::ArgGroup::new("which").required(true).args(["agents", "all"]),
        override_usage = "demi resume <AGENT>...\n       demi resume --all"
    )]
    Resume {
        #[arg(value_name = "AGENT")]
        agents: Vec<String>,
        /// Resume every interrupted or rate-limited agent (directors first).
        #[arg(long)]
        all: bool,
    },
    /// Show an agent's whole transcript.
    Show { agent: String },
    /// Remove stopped agents and their Demi logs, freeing their names.
    Remove {
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
        /// Also forget each agent's owned workspace and delete the directory, as
        /// `demi forget --delete-dir`. Merge/check changes first.
        #[arg(long)]
        forget_workspace: bool,
    },
    /// Show the full jj diff for an agent's workspace.
    Diff { agent: String },
    /// Forget agents' jj workspaces; keep the directories unless requested.
    Forget {
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
        /// Also delete the Demi-created workspace directory.
        #[arg(long)]
        delete_dir: bool,
    },
    /// List or remove hosted review artifacts.
    Artifacts(artifacts::ArtifactArgs),
    /// Exceptional operations for terminal recovery and cache maintenance.
    Ops {
        #[command(subcommand)]
        action: OpsAction,
    },
    /// Read repository boards as JSON: omit IDs to list boards, or supply a board and optional thread.
    RepoBoard(repo_board::ReadBoard),
    /// List open questions from all agents.
    Inbox,
    /// Answer an open question (a value from `demi inbox`), or cancel it.
    Answer {
        request: String,
        #[arg(required_unless_present = "cancel")]
        value: Option<String>,
        #[arg(long)]
        cancel: bool,
    },
    /// Run or manage the daemon. Without an action, runs it in the foreground.
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonAction>,
    },
    /// Internal desktop notification helper, launched with the TUI's session environment.
    #[command(name = "__notify", hide = true)]
    Notify { summary: String, body: String },
}

#[derive(Subcommand)]
enum OpsAction {
    /// Hand an agent to its own TUI; detaching does not release the lease.
    Attach {
        /// Agent name or ID prefix; use --id to select an exact full ID.
        #[arg(
            value_name = "AGENT",
            required_unless_present = "id",
            conflicts_with = "id"
        )]
        agent: Option<String>,
        /// Resolve only this exact full agent ID; never fall back to a name or prefix.
        #[arg(long, value_name = "AGENT_ID", conflicts_with = "agent")]
        id: Option<String>,
        /// Interrupt the current turn instead of waiting for it to settle.
        #[arg(long)]
        force: bool,
        /// End a stuck lease and park the agent. Refused while the
        /// interactive harness or its zmx session is live.
        #[arg(long, conflicts_with = "force")]
        release: bool,
    },
    /// Interrupt the current turn, cancelling open questions and the queue.
    Interrupt {
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
    },
    /// List managed cache scopes.
    Cache {
        /// Print the inventory as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Preview a cache prune; deletion requires --apply.
    PruneCache {
        #[arg(value_name = "SCOPE_ID")]
        scope_id: String,
        /// Delete the selected cache if it is eligible.
        #[arg(long)]
        apply: bool,
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args)]
struct Dispatch {
    /// Directory to work in (default: the current directory).
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Work in a new jj workspace of the repo containing `--cwd`.
    #[arg(long, conflicts_with_all = ["shared", "join"])]
    isolated: bool,
    /// Use the existing checkout rather than creating an independent workspace.
    #[arg(long, conflicts_with_all = ["isolated", "join", "base"])]
    shared: bool,
    /// Join an existing Demi workspace by id.
    #[arg(long, value_name = "WORKSPACE_ID", conflicts_with_all = ["isolated", "shared", "base"])]
    join: Option<String>,
    /// Refuse instead of queueing when a capacity limit is reached.
    #[arg(long)]
    no_queue: bool,
    /// Base revset pinned at dispatch (implies --isolated). Defaults to `trunk()` or the parent snapshot.
    #[arg(long)]
    base: Option<String>,
    #[arg(long)]
    name: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    thinking: Option<String>,
    /// Pi tool allowlist or modifier-only list.
    #[arg(long)]
    tools: Option<String>,
    /// MCP selection: comma-separated names, `inherit`, or `none`.
    #[arg(long)]
    mcp: Option<String>,
    #[arg(required = true, trailing_var_arg = true)]
    task: Vec<String>,
}

#[derive(Subcommand)]
enum DirectorAction {
    /// Retire the primary director and start a fresh session for its tree.
    New,
    /// Start an independent named director without replacing any other session.
    Create {
        name: String,
        /// Optional initial task for the new conversation.
        #[arg(long)]
        task: Option<String>,
    },
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Show whether the daemon is running.
    Status,
    /// Stop the daemon and its headless agents. Interactive attachments stay up.
    Stop,
    /// Stop and start the daemon. Interrupted agents require explicit resume.
    Restart,
}

fn write_stdout(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    if let Err(e) = stdout.write_fmt(args).and_then(|()| stdout.flush()) {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        panic!("failed printing to stdout: {e}");
    }
}

/// Internal helpers dispatch before paths, clients or the TUI are initialized.
fn internal(args: &[String]) -> Option<i32> {
    match args.get(1)?.as_str() {
        ATTACH_EXEC_COMMAND => Some(exec::main(&args[2..])),
        review::VIEWER_ENTRY => Some(exit_code(review::viewer_entry(&args[2..]))),
        _ => None,
    }
}

/// Private guard dispatch for the product and test multicall binaries. Keep
/// OS strings intact for inherited paths and arguments.
pub fn try_guard_entry() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    (args.next().as_deref() == Some(demi_daemon::guard::ENTRY_ARG.as_ref()))
        .then(|| guard_entry(args))
}

#[allow(unsafe_code)]
fn guard_entry(args: impl Iterator<Item = std::ffi::OsString>) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    // SAFETY: this private command runs immediately after exec; its handoff
    // descriptors are inherited and have no Rust owners in this process.
    let status = match unsafe { demi_daemon::guard::entry(args) } {
        Ok(status) => status,
        Err(error) => {
            eprintln!("demi: process guard: {error}");
            return 125;
        }
    };
    if let Some(number) = status.signal()
        && let Ok(signal) = nix::sys::signal::Signal::try_from(number)
    {
        use nix::sys::signal::{SigHandler, SigSet, SigmaskHow, pthread_sigmask, raise};
        // SAFETY: the private entry runs in a single-threaded process. The
        // guard has already reaped the child and released writer authority.
        let _ = unsafe { nix::sys::signal::signal(signal, SigHandler::SigDfl) };
        let mut set = SigSet::empty();
        set.add(signal);
        let _ = pthread_sigmask(SigmaskHow::SIG_UNBLOCK, Some(&set), None);
        let _ = raise(signal);
        return 128 + number;
    }
    status.code().unwrap_or(125)
}

fn notify(summary: &str, body: &str) -> Result<()> {
    notify_rust::Notification::new()
        .appname("demi")
        .summary(summary)
        .body(body)
        .show()
        .map(|_| ())
        .map_err(|e| format!("show desktop notification: {e}"))
}

/// Runs `demi` with full process arguments; returns the exit code.
pub fn main(args: Vec<String>) -> i32 {
    if let Some(code) = internal(&args) {
        return code;
    }
    match Cli::parse_from(&args).cmd {
        // The notification helper needs no paths or client.
        Some(Cmd::Notify { summary, body }) => exit_code(notify(&summary, &body)),
        cmd => exit_code(Paths::from_env().and_then(|p| run(&p, cmd))),
    }
}

fn exit_code(result: Result<()>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("demi: {e}");
            1
        }
    }
}

fn run(paths: &Paths, cmd: Option<Cmd>) -> Result<()> {
    match cmd {
        None => demi_tui::run(TuiHost::new(paths.clone())),
        Some(Cmd::Daemon { action: None }) => {
            demi_daemon::Config::from_env().and_then(demi_daemon::run)
        }
        Some(Cmd::Daemon {
            action: Some(action),
        }) => daemon(paths, action),
        Some(Cmd::Notify { summary, body }) => notify(&summary, &body),
        Some(Cmd::Ops {
            action:
                OpsAction::Attach {
                    agent,
                    id,
                    force,
                    release,
                },
        }) => {
            let mut client = Client::connect(paths)?;
            let agent = match (agent, id) {
                (Some(agent), None) => resolve(&mut client, &agent)?,
                (None, Some(id)) => resolve_id(&mut client, &id)?,
                _ => return Err("select an agent by name or ID".into()),
            };
            if release {
                client.attach_release(&agent.id)?;
                let now = resolve_id(&mut client, &agent.id.0)?;
                outln!(
                    "{}: lease released; {}",
                    agent.name,
                    lifecycle(&now.lifecycle)
                );
                return Ok(());
            }
            attach::run(paths, client, &agent, force)
        }
        Some(Cmd::Artifacts(args)) => artifacts::run(paths, args),
        Some(cmd) => command(&mut Client::connect(paths)?, cmd),
    }
}

fn daemon(paths: &Paths, action: DaemonAction) -> Result<()> {
    match action {
        DaemonAction::Status => match Client::connect_existing(paths) {
            Ok(mut c) => {
                let st = c.daemon_status()?;
                outln!(
                    "demid running: pid {}, {} agents ({} running), up {}s",
                    st.pid,
                    st.agents,
                    st.running,
                    st.uptime_ms / 1000
                );
                Ok(())
            }
            Err(_) => {
                outln!("demid is not running");
                Ok(())
            }
        },
        DaemonAction::Stop => stop_daemon(paths),
        DaemonAction::Restart => {
            stop_daemon(paths)?;
            Client::connect(paths)?;
            outln!("demid restarted");
            Ok(())
        }
    }
}

/// Shutdown is accepted before hello, so restart works across versions.
fn stop_daemon(paths: &Paths) -> Result<()> {
    if std::env::var_os(demi_protocol::env::SOCKET).as_deref() == Some(paths.socket().as_os_str())
        && std::env::var(demi_protocol::env::AGENT_ID).is_ok_and(|id| !id.trim().is_empty())
    {
        return Err("only the owner can stop the daemon".into());
    }
    let end = Instant::now() + client::START_WAIT;
    let mut requested = false;
    while Instant::now() < end {
        if !requested && let Ok(mut c) = Client::raw(paths) {
            c.shutdown()?;
            requested = true;
        }
        if client::daemon_lock(paths) == client::DaemonLock::Unheld {
            if !requested {
                outln!("demid is not running");
            }
            return Ok(());
        }
        std::thread::sleep(client::START_POLL);
    }
    Err("demid did not stop".into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn dispatch_placement_flags_are_mutually_exclusive() {
        for flags in [
            &["--shared"][..],
            &["--join", "workspace"],
            &["--isolated", "--base", "main"],
            &["--base", "main"],
        ] {
            let argv = ["demi", "dispatch"]
                .into_iter()
                .chain(flags.iter().copied())
                .chain(["task"]);
            assert!(Cli::try_parse_from(argv).is_ok(), "{flags:?}");
        }
        for flags in [
            &["--isolated", "--shared"][..],
            &["--join", "workspace", "--shared"],
            &["--join", "workspace", "--base", "main"],
            &["--shared", "--base", "main"],
        ] {
            let argv = ["demi", "dispatch"]
                .into_iter()
                .chain(flags.iter().copied())
                .chain(["task"]);
            assert!(Cli::try_parse_from(argv).is_err(), "{flags:?}");
        }
    }

    use super::*;
    use clap::CommandFactory;

    #[test]
    fn ops_attach_accepts_name_or_explicit_exact_id() {
        let named = Cli::try_parse_from(["demi", "ops", "attach", "worker"]).unwrap();
        assert!(matches!(
            named.cmd,
            Some(Cmd::Ops {
                action: OpsAction::Attach {
                    agent: Some(agent),
                    id: None,
                    force: false,
                    release: false,
                }
            }) if agent == "worker"
        ));

        let exact =
            Cli::try_parse_from(["demi", "ops", "attach", "--id", "ULID-123", "--force"]).unwrap();
        assert!(matches!(
            exact.cmd,
            Some(Cmd::Ops {
                action: OpsAction::Attach {
                    agent: None,
                    id: Some(id),
                    force: true,
                    release: false,
                }
            }) if id == "ULID-123"
        ));

        for args in [
            &["demi", "ops", "attach"][..],
            &["demi", "ops", "attach", "worker", "--id", "ULID-123"][..],
            &["demi", "ops", "attach", "worker", "--force", "--release"][..],
        ] {
            assert!(
                Cli::try_parse_from(args.iter().copied()).is_err(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn cache_cli_defaults_to_preview_and_supports_json() {
        let cli = Cli::try_parse_from(["demi", "ops", "prune-cache", "ws-123"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Some(Cmd::Ops {
                action: OpsAction::PruneCache {
                    scope_id,
                    apply: false,
                    json: false,
                }
            }) if scope_id == "ws-123"
        ));
        let cli = Cli::try_parse_from([
            "demi",
            "ops",
            "prune-cache",
            "repo-123",
            "--apply",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            cli.cmd,
            Some(Cmd::Ops {
                action: OpsAction::PruneCache {
                    scope_id,
                    apply: true,
                    json: true,
                }
            }) if scope_id == "repo-123"
        ));
        assert!(Cli::try_parse_from(["demi", "ops", "cache", "--json"]).is_ok());
        for retired in [
            &["demi", "tui"][..],
            &["demi", "compact", "worker"][..],
            &["demi", "thinking", "worker"][..],
            &["demi", "dequeue", "worker"][..],
            &["demi", "attach", "worker"][..],
            &["demi", "interrupt", "worker"][..],
            &["demi", "cache", "list"][..],
        ] {
            assert!(
                Cli::try_parse_from(retired.iter().copied()).is_err(),
                "{retired:?}"
            );
        }
        assert!(Cli::try_parse_from(["demi", "ops", "cache", "list"]).is_err());
        assert!(Cli::try_parse_from(["demi", "ops", "cache", "inventory"]).is_err());
        assert!(Cli::try_parse_from(["demi", "ops", "prune-cache", "ws-123", "--apply"]).is_ok());
    }

    #[test]
    fn notification_helper_stays_parseable_but_hidden() {
        let cli =
            Cli::try_parse_from(["demi", "__notify", "Worker finished", "Task complete"]).unwrap();
        assert!(
            matches!(cli.cmd, Some(Cmd::Notify { summary, body }) if summary == "Worker finished" && body == "Task complete")
        );
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("__notify"), "{help}");
    }

    #[test]
    fn cli_help_keeps_tui_entry_and_only_the_promised_flat_ops_surface() {
        let help = Cli::command().render_help().to_string();
        for visible in ["daemon", "ls", "stop", "resume", "ops"] {
            assert!(help.contains(visible), "missing {visible}: {help}");
        }
        assert!(
            help.contains("With no command, opens the interactive TUI."),
            "missing the no-command TUI entry point: {help}"
        );
        for retired in [
            "tui",
            "compact",
            "thinking",
            "dequeue",
            "attach",
            "interrupt",
            "cache",
        ] {
            assert!(
                !help
                    .lines()
                    .any(|line| line.starts_with(&format!("  {retired}"))),
                "retired top-level command {retired} still visible: {help}"
            );
        }
        let mut command = Cli::command();
        let ops = command.find_subcommand_mut("ops").unwrap();
        let ops_help = ops.render_help().to_string();
        for visible in ["attach", "interrupt", "cache", "prune-cache"] {
            assert!(ops_help.contains(visible), "missing {visible}: {ops_help}");
        }
        let attach_help = ops
            .find_subcommand_mut("attach")
            .unwrap()
            .render_help()
            .to_string();
        assert!(attach_help.contains("--id <AGENT_ID>"), "{attach_help}");
        let cache_help = ops
            .find_subcommand_mut("cache")
            .unwrap()
            .render_help()
            .to_string();
        assert!(cache_help.contains("--json"), "{cache_help}");
        assert!(
            !cache_help
                .lines()
                .any(|line| line.starts_with("  inventory")),
            "{cache_help}"
        );
    }
}
