//! The multicall `demi` binary: the CLI, `demi daemon`,
//! and the default terminal UI. `demi mcp` arrives in M4.

/// Command output: a closed pipe (`demi agent ls | head`) exits quietly.
macro_rules! outln {
    () => { $crate::write_stdout(format_args!("\n")) };
    ($($arg:tt)*) => { $crate::write_stdout(format_args!("{}\n", format_args!($($arg)*))) };
}
mod artifacts;
mod attach;
mod board;
mod client;
mod commands;
mod doctor;
mod exec;
mod host;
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
    after_help = "With no command, opens the interactive TUI.",
    defer(with_root_help)
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

fn with_root_help(command: clap::Command) -> clap::Command {
    use std::fmt::Write as _;

    fn collect(command: &clap::Command, depth: usize, rows: &mut Vec<(String, String)>) {
        for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            let label = format!("{:indent$}{}", "", sub.get_name(), indent = depth * 2);
            let about = sub.get_about().map(ToString::to_string).unwrap_or_default();
            rows.push((label, about));
            collect(sub, depth + 1, rows);
        }
    }

    // The root is initialized before clap adds its own `help` subcommand.
    // Only replace the command list; clap still renders usage and flags.
    let mut rows = Vec::new();
    collect(&command, 1, &mut rows);
    let width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0);
    let mut template = String::from(
        "\
{before-help}{about-with-newline}
{usage-heading} {usage}

Commands:
",
    );
    for (label, about) in rows {
        match about.lines().next() {
            Some(line) => writeln!(template, "{label:<width$}  {line}"),
            None => writeln!(template, "{label}"),
        }
        .expect("write to String");
    }
    template.push_str("\nOptions:\n{options}{after-help}");
    command.help_template(template)
}

#[derive(Subcommand)]
enum Cmd {
    /// Start, list, and manage agents.
    #[command(subcommand)]
    Agent(AgentAction),
    /// Send messages, interrupt turns, and handle Inbox requests.
    #[command(subcommand)]
    Message(MessageAction),
    /// Inspect models, transcripts, artifacts, and boards.
    #[command(subcommand)]
    Data(DataAction),
    /// Run or manage the daemon. Without an action, runs it in the foreground.
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonAction>,
    },
    /// Diagnose infrastructure, recover terminal sessions, and maintain managed caches.
    #[command(subcommand)]
    Repair(RepairAction),
    /// Internal desktop notification helper, launched with the TUI's session environment.
    #[command(name = "__notify", hide = true)]
    Notify { summary: String, body: String },
}

#[derive(Subcommand)]
enum AgentAction {
    /// Add an independent director or replace the primary session.
    #[command(subcommand)]
    Director(DirectorAction),
    /// Request an agent to work on a task.
    #[command(
        long_about = "Request an agent to work on a task. A successful dispatch confirms acceptance only; it does not confirm startup or workspace readiness. Check `demi agent ls` for queued, starting, workspace, or failure status."
    )]
    Dispatch(Dispatch),
    /// List agents.
    Ls {
        /// Print the rows as JSON.
        #[arg(long)]
        json: bool,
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
        override_usage = "demi agent resume <AGENT>...\n       demi agent resume --all"
    )]
    Resume {
        #[arg(value_name = "AGENT")]
        agents: Vec<String>,
        /// Resume every interrupted or rate-limited agent (directors first).
        #[arg(long)]
        all: bool,
    },
    /// Remove stopped agents and their logs; also delete workspaces they created.
    #[command(
        long_about = "Remove stopped agents and their logs. By default, also forget and delete an eligible creator's managed workspace and its cache. Check and preserve your work before removing a creator. Shared checkouts and joined workspaces are not deleted when removing their users."
    )]
    Remove {
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
        /// Keep the workspace, directory, and cache where retention is allowed.
        #[arg(long)]
        keep_workspace: bool,
    },
}

#[derive(Subcommand)]
enum MessageAction {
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
    /// Interrupt the current turn, cancelling open questions and the queue.
    Interrupt {
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
    },
    /// List or answer open requests.
    #[command(subcommand)]
    Inbox(InboxAction),
}

#[derive(Subcommand)]
enum InboxAction {
    /// List open questions from agents.
    Ls,
    /// Answer an open question (from `demi message inbox ls`), or cancel it.
    Reply {
        request: String,
        #[arg(required_unless_present = "cancel")]
        value: Option<String>,
        #[arg(long)]
        cancel: bool,
    },
}

#[derive(Subcommand)]
enum DataAction {
    /// List configured models or switch to provider/model.
    Models {
        agent: String,
        model: Option<String>,
    },
    /// Show an agent's current conversation transcript.
    Transcript { agent: String },
    /// List or remove hosted review artifacts.
    Artifacts(artifacts::ArtifactArgs),
    /// Read an agent's board, or select repository boards with --repo. Prints JSON.
    Board(board::ReadBoard),
}

#[derive(Subcommand)]
enum RepairAction {
    /// Check paths, runtime executables, and an existing daemon without changing state.
    Doctor,
    /// Inspect and prune managed cache scopes.
    #[command(subcommand)]
    Cache(CacheAction),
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
}

#[derive(Subcommand)]
enum CacheAction {
    /// List managed cache scopes.
    Ls {
        /// Print the inventory as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Preview a cache prune; deletion requires --apply.
    Prune {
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
    Recreate,
    /// Start an independent named director without replacing any other session.
    Add {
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
        Some(Cmd::Repair(RepairAction::Doctor)) => doctor::run(paths),
        Some(Cmd::Repair(RepairAction::Attach {
            agent,
            id,
            force,
            release,
        })) => {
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
        Some(Cmd::Data(DataAction::Artifacts(args))) => artifacts::run(paths, args),
        Some(cmd) => command(&mut Client::connect(paths)?, cmd),
    }
}

fn daemon(paths: &Paths, action: DaemonAction) -> Result<()> {
    match action {
        DaemonAction::Status => match Client::connect_existing(paths)? {
            Some(mut c) => {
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
            None => {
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

/// Shutdown is accepted before hello so an owner can stop an older daemon.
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
            let argv = ["demi", "agent", "dispatch"]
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
            let argv = ["demi", "agent", "dispatch"]
                .into_iter()
                .chain(flags.iter().copied())
                .chain(["task"]);
            assert!(Cli::try_parse_from(argv).is_err(), "{flags:?}");
        }
    }

    use super::*;
    use clap::CommandFactory;

    #[test]
    fn repair_attach_accepts_name_or_explicit_exact_id() {
        let named = Cli::try_parse_from(["demi", "repair", "attach", "worker"]).unwrap();
        assert!(matches!(
            named.cmd,
            Some(Cmd::Repair(RepairAction::Attach {
                agent: Some(agent), id: None, force: false, release: false,
            })) if agent == "worker"
        ));

        let exact =
            Cli::try_parse_from(["demi", "repair", "attach", "--id", "ULID-123", "--force"])
                .unwrap();
        assert!(matches!(
            exact.cmd,
            Some(Cmd::Repair(RepairAction::Attach {
                agent: None, id: Some(id), force: true, release: false,
            })) if id == "ULID-123"
        ));

        for args in [
            &[][..],
            &["worker", "--id", "ULID-123"],
            &["worker", "--force", "--release"],
        ] {
            assert!(
                parse(["repair", "attach"].into_iter().chain(args.iter().copied())).is_err(),
                "{args:?}"
            );
        }
        let help = parse(["repair", "attach", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains("--id <AGENT_ID>"), "{help}");
    }

    #[test]
    fn cache_cli_defaults_to_preview_and_supports_json() {
        let cli = parse(["repair", "cache", "prune", "ws-123"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Some(Cmd::Repair(RepairAction::Cache(CacheAction::Prune {
                scope_id, apply: false, json: false,
            }))) if scope_id == "ws-123"
        ));
        let cli = parse(["repair", "cache", "prune", "repo-123", "--apply", "--json"]).unwrap();
        assert!(matches!(
            cli.cmd,
            Some(Cmd::Repair(RepairAction::Cache(CacheAction::Prune {
                scope_id, apply: true, json: true,
            }))) if scope_id == "repo-123"
        ));
        assert!(parse(["repair", "cache", "ls", "--json"]).is_ok());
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
    fn public_cli_has_exact_leaves_with_parseable_help() {
        use std::collections::BTreeSet;
        fn leaves(command: &clap::Command, prefix: &str, names: &mut BTreeSet<String>) {
            if !command.has_subcommands() {
                names.insert(prefix.to_owned());
            }
            for child in command.get_subcommands().filter(|c| !c.is_hide_set()) {
                let path = format!("{prefix} {}", child.get_name());
                leaves(child, path.trim_start(), names);
            }
        }
        let expected = [
            ("agent director recreate", ""),
            ("agent director add", "peer --task hello"),
            ("agent dispatch", "--shared task"),
            ("agent ls", "--json"),
            ("agent stop", "--kill worker"),
            ("agent resume", "--all"),
            ("agent remove", "--keep-workspace worker"),
            ("message send", "worker --follow-up hello there"),
            ("message interrupt", "worker"),
            ("message inbox ls", ""),
            ("message inbox reply", "request yes"),
            ("data models", "worker provider/model"),
            ("data transcript", "worker"),
            ("data artifacts ls", "--json"),
            ("data artifacts remove", "--creator ID report"),
            ("data board", "--repo"),
            ("daemon status", ""),
            ("daemon stop", ""),
            ("daemon restart", ""),
            ("repair doctor", ""),
            ("repair cache ls", "--json"),
            ("repair cache prune", "scope"),
            ("repair attach", "--id ID"),
        ];
        let command = Cli::command();
        let mut actual = BTreeSet::new();
        leaves(&command, "", &mut actual);
        assert_eq!(
            actual,
            expected.iter().map(|(p, _)| p.to_string()).collect()
        );
        for (path, args) in expected {
            let leaf = path.split_whitespace();
            assert!(
                parse(leaf.clone().chain(args.split_whitespace())).is_ok(),
                "{path} {args}"
            );
            let help = parse(leaf.chain(["--help"])).err().unwrap();
            assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
            assert!(
                help.to_string().contains(&format!("Usage: demi {path}")),
                "{help}"
            );
        }
        let help = Cli::command().render_help().to_string();
        assert!(
            help.contains("With no command, opens the interactive TUI."),
            "{help}"
        );
        assert!(parse([]).unwrap().cmd.is_none());
        assert!(matches!(
            parse(["daemon"]).unwrap().cmd,
            Some(Cmd::Daemon { action: None })
        ));
    }

    #[test]
    fn both_root_help_flags_show_the_command_tree_without_private_entries() {
        use clap::error::ErrorKind;

        let help = |flag| {
            let err = parse([flag]).err().unwrap();
            assert_eq!(err.kind(), ErrorKind::DisplayHelp);
            err.to_string()
        };
        let short = help("-h");
        assert_eq!(short, help("--help"));
        assert!(short.contains("With no command, opens the interactive TUI."));
        assert!(short.contains("-h, --help") && short.contains("-V, --version"));
        assert!(short.contains("Preview a cache prune; deletion requires --apply"));
        assert!(short.contains("Check paths, runtime executables, and an existing daemon"));

        let (_, rest) = short.split_once("Commands:\n").unwrap();
        let (tree, _) = rest.split_once("\n\nOptions:\n").unwrap();
        let rows: Vec<_> = tree
            .lines()
            .map(|line| {
                let contents = line.trim_start();
                let name = contents.split_whitespace().next().unwrap();
                (line.len() - contents.len(), name)
            })
            .collect();
        assert_eq!(
            rows.iter()
                .filter_map(|&(indent, name)| (indent == 2).then_some(name))
                .collect::<Vec<_>>(),
            ["agent", "message", "data", "daemon", "repair"]
        );
        for branch in [
            [(4, "director"), (6, "recreate"), (6, "add")],
            [(4, "inbox"), (6, "ls"), (6, "reply")],
            [(4, "artifacts"), (6, "ls"), (6, "remove")],
            [(4, "cache"), (6, "ls"), (6, "prune")],
        ] {
            assert!(rows.windows(branch.len()).any(|w| w == branch), "{short}");
        }
        for hidden in [
            "__notify",
            ATTACH_EXEC_COMMAND,
            review::VIEWER_ENTRY,
            demi_daemon::guard::ENTRY_ARG,
            "forget",
            "diff",
        ] {
            assert!(rows.iter().all(|&(_, name)| name != hidden), "{short}");
        }
        assert_eq!(
            parse(["--tree"]).err().unwrap().kind(),
            ErrorKind::UnknownArgument
        );
    }

    #[test]
    fn dispatch_help_distinguishes_acceptance_from_startup() {
        let help = parse(["agent", "dispatch", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains("confirms acceptance only"), "{help}");
        assert!(
            help.contains("does not confirm startup or workspace readiness"),
            "{help}"
        );
        assert!(help.contains("demi agent ls"), "{help}");
    }

    #[test]
    fn nested_help_stays_scoped_and_keeps_long_descriptions() {
        for args in [["agent", "remove", "--help"], ["help", "agent", "remove"]] {
            let err = parse(args).err().unwrap();
            assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
            let help = err.to_string();
            assert!(help.contains("Usage: demi agent remove"), "{help}");
            assert!(
                help.contains("Shared checkouts and joined workspaces"),
                "{help}"
            );
            assert!(help.contains("--keep-workspace"), "{help}");
            assert!(!help.contains("Commands:") && !help.contains("Preview a cache prune"));
        }
    }

    #[test]
    fn retired_paths_and_flags_are_not_even_hidden_aliases() {
        for retired in [
            "director new",
            "director create peer",
            "dispatch task",
            "ls",
            "send worker hi",
            "model worker",
            "stop worker",
            "resume worker",
            "show worker",
            "remove worker",
            "diff worker",
            "forget worker",
            "artifacts list",
            "ops attach worker",
            "repo-board",
            "inbox",
            "answer request yes",
            "tui",
            "compact worker",
            "thinking worker",
            "dequeue worker",
            "attach worker",
            "interrupt worker",
            "cache list",
            "agent director new",
            "agent director create peer",
            "agent diff worker",
            "agent forget worker",
            "agent remove --forget-workspace worker",
            "data inbox",
            "data artifacts list",
            "doctor",
            "repair cache inventory",
            "repair prune-cache scope",
        ] {
            assert!(parse(retired.split_whitespace()).is_err(), "{retired}");
        }
    }

    #[test]
    fn board_requires_a_selector_except_for_repo_catalog() {
        for args in [
            "--repo",
            "--repo repo thread --limit 50 --after CURSOR",
            "agent",
            "agent thread --after CURSOR --limit 1",
        ] {
            assert!(
                parse(["data", "board"].into_iter().chain(args.split_whitespace())).is_ok(),
                "{args}"
            );
        }
        for args in [
            "",
            "--repo --limit 1",
            "--repo --after CURSOR",
            "agent --limit 0",
            "--repo repo --limit 51",
            "agent thread extra",
        ] {
            assert!(
                parse(["data", "board"].into_iter().chain(args.split_whitespace())).is_err(),
                "{args}"
            );
        }
    }

    fn parse<'a>(args: impl IntoIterator<Item = &'a str>) -> std::result::Result<Cli, clap::Error> {
        Cli::try_parse_from(["demi"].into_iter().chain(args))
    }
}
