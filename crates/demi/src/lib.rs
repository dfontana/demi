//! The multicall `demi` binary (DESIGN §3): the CLI, `demi daemon`,
//! `demi shim`, and the default terminal UI. `demi mcp` arrives in M4.

/// `println!` for command output: a closed pipe (`demi ls | head`) ends
/// the process quietly instead of panicking.
macro_rules! outln {
    () => {
        $crate::write_stdout(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::write_stdout(format_args!("{}\n", format_args!($($arg)*)))
    };
}

/// `print!` with the same broken-pipe handling as `outln!`.
macro_rules! out {
    ($($arg:tt)*) => {
        $crate::write_stdout(format_args!($($arg)*))
    };
}

mod attach;
mod client;
mod exec;

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Args, Parser, Subcommand};
use demi_daemon::paths::Paths;
use demi_daemon::util::Result;
use demi_protocol::agent::{AgentRow, Lifecycle, McpSel, StopReason};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelInfo,
    ModelsResult,
};
use demi_protocol::daemon::{
    AgentDetail, InterruptResult, Notification, SendMode, StopMode, TuiPresenceParams,
};
use demi_protocol::history::{TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, RequestId};
use demi_protocol::interaction::InteractionResponse;
use serde_json::{Value, json};

pub use client::Client;

#[derive(Parser)]
#[command(
    name = "demi",
    version,
    about = "One terminal to direct many coding agents"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Open the interactive terminal UI.
    Tui,
    /// Start or replace the global director.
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
    /// Ask Pi to compact the session; instructions are optional.
    Compact {
        agent: String,
        #[arg(value_name = "INSTRUCTIONS", trailing_var_arg = true, num_args = 0..)]
        instructions: Vec<String>,
    },
    /// List configured models or switch to provider/model.
    Model {
        agent: String,
        model: Option<String>,
    },
    /// List the current model's thinking levels or select one.
    Thinking {
        agent: String,
        level: Option<String>,
    },
    /// Interrupt the current turn, cancelling open questions and the queue.
    Interrupt {
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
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
        /// Resume every interrupted agent (directors first).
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
    /// Hand an agent to its own TUI; detaching does not release the lease.
    Attach {
        agent: String,
        /// Interrupt the current turn instead of waiting for it to settle.
        #[arg(long)]
        force: bool,
        /// End a stuck lease and park the agent. Refused while the
        /// interactive harness or its zmx session is live.
        #[arg(long, conflicts_with = "force")]
        release: bool,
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

#[derive(Args)]
struct Dispatch {
    /// Directory to work in (default: the current directory).
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Work in a new jj workspace of the repo containing `--cwd`.
    #[arg(long)]
    isolated: bool,
    /// Refuse instead of queueing when a capacity limit is reached.
    #[arg(long)]
    no_queue: bool,
    /// Base revision for the workspace (implies --isolated; otherwise `trunk()`, or frozen parent for nested dispatch).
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
    /// Retire the current idle director and start a fresh session.
    New,
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Show whether the daemon is running.
    Status,
    /// Stop the daemon. Agents keep running under their shims.
    Stop,
    /// Stop and start the daemon (after an upgrade). Agents keep running.
    Restart,
}

/// Writes command output; exits 0 once the reader has gone away.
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

/// Runs `demi` with full process arguments; returns the exit code.
pub fn main(args: Vec<String>) -> i32 {
    // The shim forks, so it runs before anything else touches the process.
    if args.get(1).map(String::as_str) == Some("shim") {
        demi_shim::main(&args[2..]);
    }
    if args.get(1).map(String::as_str) == Some("attach-exec") {
        return exec::main(&args[2..]);
    }
    let cli = Cli::parse_from(&args);
    let r = Paths::from_env().and_then(|p| run(&p, cli.cmd));
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("demi: {e}");
            1
        }
    }
}

fn run(paths: &Paths, cmd: Option<Cmd>) -> Result<()> {
    match cmd {
        None | Some(Cmd::Tui) => demi_tui::run(TuiHost::new(paths.clone())),
        Some(Cmd::Daemon { action: None }) => {
            demi_daemon::Config::from_env().and_then(demi_daemon::run)
        }
        Some(Cmd::Daemon {
            action: Some(action),
        }) => daemon(paths, action),
        Some(Cmd::Notify { summary, body }) => notify_rust::Notification::new()
            .appname("demi")
            .summary(&summary)
            .body(&body)
            .show()
            .map(|_| ())
            .map_err(|e| format!("show desktop notification: {e}")),
        Some(Cmd::Attach {
            agent,
            force,
            release,
        }) => {
            let mut client = Client::connect(paths)?;
            let agent = resolve(&mut client, &agent)?;
            if release {
                client.call("attach.release", json!({"id": agent.id}))?;
                // A cancelled wait leaves the agent running; a stuck lease parks it.
                let now = resolve(&mut client, &agent.id.0)?;
                outln!(
                    "{}: lease released; {}",
                    agent.name,
                    lifecycle(&now.lifecycle)
                );
                return Ok(());
            }
            attach::run(paths, client, &agent, force)
        }
        Some(cmd) => {
            let mut c = Client::connect(paths)?;
            command(&mut c, cmd)
        }
    }
}

struct TuiHost {
    paths: Paths,
    client: Option<Client>,
    presence: Option<TuiPresenceParams>,
}

impl TuiHost {
    fn new(paths: Paths) -> Self {
        Self {
            paths,
            client: None,
            presence: None,
        }
    }

    fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        if self.client.is_none() {
            let mut client = Client::connect_tui(&self.paths)?;
            if let Some(presence) = &self.presence {
                client.call("tui.presence", json!(presence))?;
            }
            self.client = Some(client);
        }
        let result = self
            .client
            .as_mut()
            .expect("connected")
            .call(method, params);
        if result.is_err() {
            // The next call reconnects and says hello again.
            self.client = None;
        }
        result
    }
}

/// The TUI's push stream: its own connection, read on the TUI's reader thread.
struct Subscription(Client);

impl demi_tui::Subscription for Subscription {
    fn next(&mut self) -> Result<Notification> {
        let v = self.0.notification()?;
        serde_json::from_value(v).map_err(|e| format!("decode notification: {e}"))
    }
}

impl demi_tui::Host for TuiHost {
    fn subscribe(
        &mut self,
        since: BTreeMap<AgentId, Cursor>,
    ) -> Result<Box<dyn demi_tui::Subscription>> {
        let mut client = Client::connect_tui(&self.paths)?;
        client.call("events.subscribe", json!({"since": since}))?;
        Ok(Box::new(Subscription(client)))
    }

    fn snapshot(&mut self) -> Result<demi_tui::Snapshot> {
        self.rpc("director.ensure", json!({}))?;
        let agents = serde_json::from_value(self.rpc("agents.list", json!({}))?)
            .map_err(|e| format!("decode agent rows: {e}"))?;
        let requests = serde_json::from_value(self.rpc("requests.list", json!({}))?)
            .map_err(|e| format!("decode inbox: {e}"))?;
        let notification_settings = self
            .client
            .as_ref()
            .expect("RPC connected")
            .notification_settings();
        Ok(demi_tui::Snapshot {
            agents,
            requests,
            notification_settings,
        })
    }

    fn transcript(
        &mut self,
        id: &AgentId,
        before: Option<TranscriptPosition>,
    ) -> Result<TranscriptPage> {
        serde_json::from_value(self.rpc("transcript.get", json!({"id": id, "before": before}))?)
            .map_err(|e| format!("decode transcript: {e}"))
    }

    fn send(&mut self, id: &AgentId, text: String, mode: SendMode) -> Result<()> {
        self.rpc("agents.send", json!({"id": id, "text": text, "mode": mode}))?;
        Ok(())
    }

    fn interrupt(&mut self, id: &AgentId) -> Result<Vec<String>> {
        let r: InterruptResult =
            serde_json::from_value(self.rpc("agents.interrupt", json!({"id": id}))?)
                .map_err(|e| format!("decode interrupt: {e}"))?;
        Ok(r.cleared)
    }

    fn dequeue(&mut self, id: &AgentId) -> Result<Vec<String>> {
        let r: InterruptResult =
            serde_json::from_value(self.rpc("agents.dequeue", json!({"id": id}))?)
                .map_err(|e| format!("decode dequeue: {e}"))?;
        Ok(r.cleared)
    }

    fn stop(&mut self, id: &AgentId, mode: StopMode) -> Result<Lifecycle> {
        self.rpc("agents.stop", json!({"id": id, "mode": mode}))?;
        let now: AgentDetail = serde_json::from_value(self.rpc("agents.get", json!({"id": id}))?)
            .map_err(|e| format!("decode agent: {e}"))?;
        Ok(now.row.lifecycle)
    }

    fn resume(&mut self, id: &AgentId) -> Result<()> {
        self.rpc("agents.resume", json!({"id": id}))?;
        Ok(())
    }

    fn respond(&mut self, id: &RequestId, response: InteractionResponse) -> Result<()> {
        self.rpc(
            "requests.respond",
            json!({"requestId": id, "response": response}),
        )?;
        Ok(())
    }

    fn commands(&mut self, id: &AgentId) -> Result<Vec<AgentCommand>> {
        serde_json::from_value(self.rpc("agents.commands", json!({"id": id}))?)
            .map_err(|e| format!("decode slash commands: {e}"))
    }

    fn compact(&mut self, id: &AgentId, instructions: Option<String>) -> Result<CompactResult> {
        serde_json::from_value(self.rpc(
            "agents.compact",
            json!({"id": id, "instructions": instructions}),
        )?)
        .map_err(|e| format!("decode compact result: {e}"))
    }

    fn configure(
        &mut self,
        id: &AgentId,
        model: Option<String>,
        thinking: Option<String>,
    ) -> Result<ConfigureResult> {
        serde_json::from_value(self.rpc(
            "agents.configure",
            json!({"id": id, "model": model, "thinking": thinking}),
        )?)
        .map_err(|e| format!("decode configure result: {e}"))
    }

    fn models(&mut self, id: &AgentId) -> Result<ModelsResult> {
        serde_json::from_value(self.rpc("agents.models", json!({"id": id}))?)
            .map_err(|e| format!("decode models: {e}"))
    }

    fn control(&mut self, id: &AgentId, action: AgentControl) -> Result<AgentControlResult> {
        serde_json::from_value(self.rpc("agents.control", json!({"id": id, "action": action}))?)
            .map_err(|e| format!("decode session control: {e}"))
    }

    fn action(&mut self, action: demi_tui::HostAction) -> Result<Box<dyn demi_tui::ActionJob>> {
        let demi_tui::HostAction::Attach(id) = action;
        Ok(Box::new(attach::TuiAttach::new(self.paths.clone(), id)))
    }

    fn presence(&mut self, presence: TuiPresenceParams) -> Result<()> {
        self.presence = Some(presence.clone());
        self.rpc("tui.presence", json!(presence)).map(drop)
    }
}

fn daemon(paths: &Paths, action: DaemonAction) -> Result<()> {
    match action {
        DaemonAction::Status => match Client::connect_existing(paths) {
            Ok(mut c) => {
                let st = c.call("daemon.status", json!({}))?;
                outln!(
                    "demid running: pid {}, {} agents ({} running), up {}s",
                    st["pid"],
                    st["agents"],
                    st["running"],
                    st["uptimeMs"].as_u64().unwrap_or(0) / 1000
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

/// `daemon.shutdown` is accepted before `hello`, so this works across
/// protocol versions.
fn stop_daemon(paths: &Paths) -> Result<()> {
    let Ok(mut c) = Client::raw(paths) else {
        outln!("demid is not running");
        return Ok(());
    };
    c.call("daemon.shutdown", json!({}))?;
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if Client::raw(paths).is_err() && !lock_held(paths) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err("demid did not stop".into())
}

fn lock_held(paths: &Paths) -> bool {
    use nix::fcntl::{Flock, FlockArg};
    let Ok(f) = std::fs::OpenOptions::new().write(true).open(paths.lock()) else {
        return false;
    };
    Flock::lock(f, FlockArg::LockExclusiveNonblock).is_err()
}

impl Client {
    fn connect_existing(paths: &Paths) -> Result<Client> {
        let mut c = Client::raw(paths)?;
        c.hello(paths)?;
        Ok(c)
    }
}

fn rows(c: &mut Client) -> Result<Vec<AgentRow>> {
    serde_json::from_value(c.call("agents.list", json!({}))?).map_err(|e| e.to_string())
}

/// An agent by name (`w3`) or id prefix.
fn resolve(c: &mut Client, who: &str) -> Result<AgentRow> {
    resolve_in(&rows(c)?, who)
}

fn resolve_in(rows: &[AgentRow], who: &str) -> Result<AgentRow> {
    if let Some(r) = rows.iter().find(|r| r.name == who) {
        return Ok(r.clone());
    }
    let up = who.to_ascii_uppercase();
    let hits: Vec<&AgentRow> = rows.iter().filter(|r| r.id.0.starts_with(&up)).collect();
    match hits.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(format!("no agent named {who}")),
        _ => Err(format!("{who} matches {} agents", hits.len())),
    }
}

fn model_label(model: &ModelInfo) -> String {
    let label = model.name.as_deref().unwrap_or(&model.id);
    format!("{}/{} · {}", model.provider, model.id, label)
}

fn parse_mcp_selection(value: &str) -> McpSel {
    match value.trim() {
        "inherit" => McpSel::Inherit,
        "none" => McpSel::None,
        names => McpSel::Names(
            names
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect(),
        ),
    }
}

/// After forgetting a stale workspace: where jj kept its unsaved edits.
/// The forget stood, but the workspace's cache directory is still on disk.
fn cache_warning_line(name: &str, warning: &Value) {
    if let Some(w) = warning.as_str() {
        eprintln!("{name}: warning: {w}; delete it by hand if you want the space back");
    }
}

fn kept_edits_line(name: &str, kept: &Value) {
    let Some(commit) = kept["commit"].as_str() else {
        return;
    };
    let files: Vec<&str> = kept["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    outln!(
        "{name}: its workspace was stale; unsaved edits ({}) were kept in commit {commit}. Restore what you want from it (`jj restore --from {commit} <files>`, whole files) or `jj abandon {commit}`.",
        files.join(", ")
    );
}

/// `demi ls`'s DIFF cell: `+12 -3`, blank when unchanged, and `stale` when
/// the workspace's commit was rewritten elsewhere (its diffstat predates it).
fn diff_cell(r: &AgentRow) -> String {
    let diff = r
        .diffstat
        .as_ref()
        .filter(|d| d.files > 0)
        .map_or(String::new(), |d| format!("+{} -{}", d.added, d.removed));
    match (r.workspace_stale, diff.is_empty()) {
        (false, _) => diff,
        (true, true) => "stale".to_owned(),
        (true, false) => format!("{diff} stale"),
    }
}

fn lifecycle(l: &Lifecycle) -> String {
    match l {
        Lifecycle::Stopped(StopReason::RateLimited { .. }) => "rate-limited".into(),
        Lifecycle::Stopped(StopReason::User) => "stopped".into(),
        Lifecycle::Parked { auto: Some(info) } => {
            format!("auto-parked-{}m", info.idle_minutes)
        }
        Lifecycle::Failed { .. } => "failed".into(),
        other => serde_json::to_value(other).unwrap()["state"]
            .as_str()
            .unwrap_or("?")
            .into(),
    }
}

fn command(c: &mut Client, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Director {
            action: DirectorAction::New,
        } => {
            let result = c.call("director.new", json!({}))?;
            outln!(
                "{}  {} (fresh director session)",
                result["name"].as_str().unwrap_or("director"),
                result["id"].as_str().unwrap_or("?")
            );
        }
        Cmd::Notify { .. } => {
            return Err("internal notification helper must not use the daemon client".into());
        }
        Cmd::Dispatch(d) => {
            let cwd = match d.cwd {
                Some(p) => {
                    std::fs::canonicalize(&p).map_err(|e| format!("{}: {e}", p.display()))?
                }
                None => std::env::current_dir().map_err(|e| e.to_string())?,
            };
            let mut spec = json!({"task": d.task.join(" "), "role": "worker", "cwd": cwd, "noQueue": d.no_queue});
            if d.isolated || d.base.is_some() {
                spec["workspace"] = json!({"kind": "isolated", "base": d.base});
            }
            if let Some(n) = d.name {
                spec["name"] = json!(n);
            }
            if let Some(m) = d.model {
                spec["model"] = json!(m);
            }
            if let Some(t) = d.thinking {
                spec["thinking"] = json!(t);
            }
            if let Some(t) = d.tools {
                spec["tools"] = json!(t);
            }
            if let Some(selection) = d.mcp {
                spec["mcp"] = json!(parse_mcp_selection(&selection));
            }
            let r = c.call("agents.spawn", spec)?;
            outln!(
                "{}  {}",
                r["name"].as_str().unwrap_or("?"),
                r["id"].as_str().unwrap_or("?")
            );
        }
        Cmd::Ls { json } => {
            let rows = rows(c)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&rows).unwrap());
                return Ok(());
            }
            // Size NAME and STATE to content (e.g. `auto-parked-<N>m`, retired
            // director names) so later columns stay aligned.
            let name_w = rows.iter().map(|r| r.name.len()).fold(10, usize::max);
            let state_w = rows
                .iter()
                .map(|r| lifecycle(&r.lifecycle).len())
                .fold(13, usize::max);
            let diff_w = rows.iter().map(|r| diff_cell(r).len()).fold(11, usize::max);
            outln!(
                "{:<name_w$} {:<state_w$} {:<13} {:>5} {:>8} {:>3} {:>diff_w$}  CWD",
                "NAME",
                "STATE",
                "STATUS",
                "CTX",
                "COST",
                "?",
                "DIFF"
            );
            let mut reasons = Vec::new();
            let mut notices = Vec::new();
            for r in rows {
                if let Some(notice) = &r.workspace_notice {
                    notices.push((r.name.clone(), notice.clone()));
                }
                if r.held > 0 {
                    let n = r.held;
                    notices.push((
                        r.name.clone(),
                        format!(
                            "{n} held message{} wait{} for its next send or resume",
                            if n == 1 { "" } else { "s" },
                            if n == 1 { "s" } else { "" }
                        ),
                    ));
                }
                match &r.lifecycle {
                    Lifecycle::Interrupted {
                        reason: Some(reason),
                    }
                    | Lifecycle::Failed { message: reason } => {
                        reasons.push((r.name.clone(), lifecycle(&r.lifecycle), reason.clone()));
                    }
                    _ => {}
                }
                // A failed agent never ran a turn; its initial status would mislead.
                let status = match r.lifecycle {
                    Lifecycle::Failed { .. } => "failed".to_owned(),
                    _ => serde_json::to_value(r.status)
                        .unwrap()
                        .as_str()
                        .unwrap_or("?")
                        .to_owned(),
                };
                let ctx = r
                    .usage
                    .as_ref()
                    .and_then(|u| u.context.as_ref()?.percent)
                    .map_or("-".into(), |p| format!("{p:.0}%"));
                let cost = r
                    .usage
                    .as_ref()
                    .and_then(|u| u.cost_usd)
                    .map_or("-".into(), |c| format!("${c:.2}"));
                let req = if r.open_requests > 0 {
                    r.open_requests.to_string()
                } else {
                    "-".into()
                };
                let diff = diff_cell(&r);
                // The jj workspace name, as `jj log` shows it (`demi-scout@`).
                let jj = r
                    .jj_workspace
                    .as_ref()
                    .map_or(String::new(), |n| format!("  ({n}@)"));
                outln!(
                    "{:<name_w$} {:<state_w$} {:<13} {:>5} {:>8} {:>3} {:>diff_w$}  {}{jj}",
                    r.name,
                    lifecycle(&r.lifecycle),
                    status,
                    ctx,
                    cost,
                    req,
                    diff,
                    r.cwd.display()
                );
            }
            for (name, notice) in notices {
                outln!("\n{name}: {notice}");
            }
            for (name, state, reason) in reasons {
                let mut lines = reason.lines();
                outln!("\n{name} {state}: {}", lines.next().unwrap_or(""));
                for line in lines {
                    outln!("  | {line}");
                }
            }
        }
        Cmd::Send {
            agent,
            follow_up,
            steer,
            text,
        } => {
            let a = resolve(c, &agent)?;
            let mode = if follow_up {
                "follow_up"
            } else if steer {
                "steer"
            } else {
                "auto"
            };
            let r = c.call(
                "agents.send",
                json!({"id": a.id, "text": text.join(" "), "mode": mode}),
            )?;
            outln!("{}: {}", a.name, r.as_str().unwrap_or("sent"));
        }
        Cmd::Compact {
            agent,
            instructions,
        } => {
            let a = resolve(c, &agent)?;
            let instructions = (!instructions.is_empty()).then(|| instructions.join(" "));
            let result: CompactResult = serde_json::from_value(c.call(
                "agents.compact",
                json!({"id": a.id, "instructions": instructions}),
            )?)
            .map_err(|e| format!("decode compact result: {e}"))?;
            let before = result
                .tokens_before
                .map_or_else(|| "unknown".into(), |n| n.to_string());
            let after = result
                .estimated_tokens_after
                .map_or_else(|| "unknown".into(), |n| n.to_string());
            outln!(
                "{}: compacted ({before} tokens before; ~{after} after)",
                a.name
            );
        }
        Cmd::Model { agent, model } => {
            let a = resolve(c, &agent)?;
            if let Some(model) = model {
                let result: ConfigureResult = serde_json::from_value(
                    c.call("agents.configure", json!({"id": a.id, "model": model}))?,
                )
                .map_err(|e| format!("decode model result: {e}"))?;
                outln!(
                    "{}: model {}{}",
                    a.name,
                    result.model.as_deref().unwrap_or("unchanged"),
                    result
                        .thinking
                        .as_deref()
                        .map_or(String::new(), |level| format!(" · thinking {level}"))
                );
            } else {
                let result: ModelsResult =
                    serde_json::from_value(c.call("agents.models", json!({"id": a.id}))?)
                        .map_err(|e| format!("decode model list: {e}"))?;
                if let Some(current) = result.current_model {
                    outln!("{}: current model {current}", a.name);
                }
                for model in result.models {
                    outln!("  {}", model_label(&model));
                }
            }
        }
        Cmd::Thinking { agent, level } => {
            let a = resolve(c, &agent)?;
            if let Some(level) = level {
                let result: ConfigureResult = serde_json::from_value(
                    c.call("agents.configure", json!({"id": a.id, "thinking": level}))?,
                )
                .map_err(|e| format!("decode thinking result: {e}"))?;
                outln!(
                    "{}: thinking {}{}",
                    a.name,
                    result.thinking.as_deref().unwrap_or("unchanged"),
                    result
                        .model
                        .as_deref()
                        .map_or(String::new(), |model| format!(" · model {model}"))
                );
            } else {
                let result: ModelsResult =
                    serde_json::from_value(c.call("agents.models", json!({"id": a.id}))?)
                        .map_err(|e| format!("decode thinking levels: {e}"))?;
                outln!(
                    "{}: thinking {}",
                    a.name,
                    result.thinking.as_deref().unwrap_or("unknown")
                );
                outln!("  {}", result.thinking_levels.join(" · "));
            }
        }
        Cmd::Interrupt { agents } => each_agent(c, agents, "interrupted", |c, a| {
            let r: InterruptResult =
                serde_json::from_value(c.call("agents.interrupt", json!({"id": a.id}))?)
                    .map_err(|e| e.to_string())?;
            // Queued messages come back to the owner, not lost.
            for text in r.cleared {
                outln!("{}: cleared from the queue: {text}", a.name);
            }
            outln!("{}: interrupted", a.name);
            Ok(())
        })?,
        Cmd::Stop { agents, kill } => each_agent(c, agents, "stopped", |c, a| {
            let mode = if kill { "kill" } else { "park" };
            c.call("agents.stop", json!({"id": a.id, "mode": mode}))?;
            // Report what the agent is now: stopping a failed or exited
            // agent changes nothing.
            let now = resolve(c, &a.id.0)?;
            outln!("{}: {}", a.name, lifecycle(&now.lifecycle));
            Ok(())
        })?,
        Cmd::Resume { agents, all: false } => each_agent(c, agents, "resumed", |c, a| {
            c.call("agents.resume", json!({"id": a.id}))?;
            let now = resolve(c, &a.id.0)?;
            outln!(
                "{}: {}",
                a.name,
                if now.lifecycle == Lifecycle::Queued {
                    "queued"
                } else {
                    "resumed"
                }
            );
            Ok(())
        })?,
        Cmd::Resume { all: true, .. } => {
            let rows = rows(c)?;
            let ids = demi_tui::resume_all_order(&rows);
            if ids.is_empty() {
                outln!("no interrupted agents");
            }
            let mut refused = 0;
            for id in &ids {
                let name = rows.iter().find(|r| &r.id == id).map_or("?", |r| &r.name);
                match c.call("agents.resume", json!({"id": id})) {
                    Ok(_) => {
                        let now = resolve(c, &id.0)?;
                        outln!(
                            "{name}: {}",
                            if now.lifecycle == Lifecycle::Queued {
                                "queued"
                            } else {
                                "resumed"
                            }
                        );
                    }
                    Err(e) => {
                        refused += 1;
                        eprintln!("{name}: not resumed: {e}");
                    }
                }
            }
            if refused > 0 {
                return Err(format!("{refused} of {} agents not resumed", ids.len()));
            }
        }
        Cmd::Remove {
            mut agents,
            forget_workspace,
        } => {
            // Leaf first: a parent is refused while its children remain, so
            // `demi remove lead kid` removes `kid` before `lead`.
            let all = rows(c)?;
            agents
                .sort_by_key(|who| std::cmp::Reverse(resolve_in(&all, who).map_or(0, |r| r.depth)));
            // A workspace shared within the batch is forgotten by its last
            // remover: the daemon refuses while another agent, even a parked
            // one, still uses it.
            let mut pending: Vec<_> = agents
                .iter()
                .map(|who| resolve_in(&all, who).ok().and_then(|r| r.workspace_id))
                .collect();
            pending.reverse();
            each_agent(c, agents, "removed", |c, a| {
                if let Some(i) = pending.iter().rposition(|w| *w == a.workspace_id) {
                    pending.remove(i);
                }
                let forget = forget_workspace
                    && !(a.workspace_id.is_some() && pending.contains(&a.workspace_id));
                let r = c.call(
                    "agents.remove",
                    json!({"id": a.id, "workspace": if forget { "forget" } else { "keep" }}),
                )?;
                outln!("{}: removed", a.name);
                kept_edits_line(&a.name, &r["keptEdits"]);
                // Another agent (the owner, or a sibling that joined) still uses
                // the workspace: it isn't this removal's to forget.
                if r["workspaceForgotten"] != true
                    && let Some(path) = r["workspacePath"].as_str()
                    && !workspace_in_use(c, r["workspaceId"].as_str())?
                {
                    // The agent is gone, so `demi forget <agent>` can no longer find it.
                    outln!(
                        "Workspace kept at {path}; forget it from its repo with `jj workspace forget {}`. Next time, run `demi forget {}` before `demi remove`.",
                        r["jjWorkspace"].as_str().unwrap_or("demi-<id>"),
                        a.name
                    );
                }
                Ok(())
            })?
        }
        Cmd::Show { agent } => {
            let a = resolve(c, &agent)?;
            let mut entries = Vec::new();
            let mut unavailable = std::collections::BTreeSet::new();
            let mut before = Value::Null;
            loop {
                let mut t = c.call(
                    "transcript.get",
                    json!({"id": a.id, "limit": 1000, "before": before}),
                )?;
                let mut page = match t["entries"].take() {
                    Value::Array(v) => v,
                    _ => Vec::new(),
                };
                page.append(&mut entries);
                entries = page;
                unavailable.extend(
                    t["unavailableLaunches"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_u64),
                );
                before = t["before"].take();
                if before.is_null() {
                    break;
                }
            }
            if !unavailable.is_empty() {
                let days = demi_daemon::config::logs_from_env()
                    .map_or_else(|_| "N".into(), |l| l.retention_days.to_string());
                let session = match a.harness {
                    demi_protocol::agent::HarnessId::Pi => "Pi's session file",
                    _ => "the harness session file",
                };
                for n in unavailable {
                    eprintln!(
                        "launch {n}'s log expired after {days} days (logs.retention_days); {session} still has it"
                    );
                }
            }
            for e in &entries {
                if let Some(line) = entry_line(&e["update"]) {
                    outln!("{line}");
                }
            }
        }
        Cmd::Diff { agent } => {
            let a = resolve(c, &agent)?;
            let diff = c.call("workspaces.diff", json!({"id": a.id}))?;
            match diff.as_str().unwrap_or_default() {
                "" => outln!("(no changes)"),
                diff => out!("{diff}"),
            }
        }
        Cmd::Forget { agents, delete_dir } => each_agent(c, agents, "forgotten", |c, a| {
            let result = c.call(
                "workspaces.forget",
                json!({"id": a.id, "deleteDir": delete_dir}),
            )?;
            if delete_dir {
                outln!("{}: forgotten; directory deleted", a.name);
            } else {
                outln!(
                    "{}: forgotten; directory kept at {}",
                    a.name,
                    result["path"].as_str().unwrap_or("?")
                );
            }
            kept_edits_line(&a.name, &result["keptEdits"]);
            cache_warning_line(&a.name, &result["cacheWarning"]);
            Ok(())
        })?,
        Cmd::Inbox => {
            let names: std::collections::HashMap<String, String> =
                rows(c)?.into_iter().map(|r| (r.id.0, r.name)).collect();
            let reqs = c.call("requests.list", json!({}))?;
            for r in reqs.as_array().into_iter().flatten() {
                let agent = r["agentId"].as_str().unwrap_or("?");
                let body = &r["body"]["request"];
                let choices = answer_schema(body)["enum"]
                    .as_array()
                    .map(|o| {
                        let o: Vec<&str> = o.iter().filter_map(Value::as_str).collect();
                        format!("  [{}]", o.join(" | "))
                    })
                    .unwrap_or_default();
                outln!(
                    "{}  {}  {}{choices}",
                    r["id"].as_str().unwrap_or("?"),
                    names.get(agent).map_or(agent, String::as_str),
                    body["message"].as_str().unwrap_or("").replace('\n', " ")
                );
            }
        }
        Cmd::Answer {
            request,
            value,
            cancel,
        } => {
            let reqs = c.call("requests.list", json!({}))?;
            let req = reqs
                .as_array()
                .into_iter()
                .flatten()
                .find(|r| r["id"] == request.as_str())
                .ok_or_else(|| format!("no open request {request}"))?;
            let response = if cancel {
                json!({"action": "cancel"})
            } else {
                let value = value.unwrap_or_default();
                let schema = answer_schema(&req["body"]["request"]);
                let answer = if schema["type"] == "boolean" {
                    match value.to_ascii_lowercase().as_str() {
                        "y" | "yes" | "true" => json!(true),
                        "n" | "no" | "false" => json!(false),
                        _ => return Err("answer yes or no".into()),
                    }
                } else {
                    json!(value)
                };
                json!({"action": "accept", "content": {"answer": answer}})
            };
            c.call(
                "requests.respond",
                json!({"requestId": request, "response": {"kind": "elicitation", "response": response}}),
            )?;
        }
        Cmd::Tui | Cmd::Attach { .. } | Cmd::Daemon { .. } => {
            unreachable!("handled before connecting")
        }
    }
    Ok(())
}

/// Runs `each` for every named agent in order, carrying on past failures.
/// All names are resolved against one listing first, so an earlier removal
/// can't make a later prefix match another agent; an agent named twice runs
/// once. A single agent's error is returned as is; with several, each
/// failure is printed and the command fails with a count.
/// Some agent row still uses workspace `ws_id`.
fn workspace_in_use(c: &mut Client, ws_id: Option<&str>) -> Result<bool> {
    let Some(ws_id) = ws_id else {
        return Ok(false);
    };
    Ok(rows(c)?
        .iter()
        .any(|o| o.workspace_id.as_ref().is_some_and(|w| w.0 == ws_id)))
}

fn each_agent(
    c: &mut Client,
    agents: Vec<String>,
    verb: &str,
    mut each: impl FnMut(&mut Client, &AgentRow) -> Result<()>,
) -> Result<()> {
    let rows = rows(c)?;
    let (mut ids, mut unknown) = (HashSet::new(), HashSet::new());
    let targets: Vec<(String, Result<AgentRow>)> = agents
        .into_iter()
        .map(|who| {
            let row = resolve_in(&rows, &who);
            (who, row)
        })
        .filter(|(who, row)| match row {
            Ok(r) => ids.insert(r.id.clone()),
            Err(_) => unknown.insert(who.clone()),
        })
        .collect();
    if let [(_, row)] = targets.as_slice() {
        return each(c, row.as_ref().map_err(Clone::clone)?);
    }
    let mut failed = 0;
    for (who, row) in &targets {
        let done = match row {
            Ok(a) => each(c, a),
            Err(e) => Err(e.clone()),
        };
        if let Err(e) = done {
            failed += 1;
            eprintln!("{who}: not {verb}: {e}");
        }
    }
    if failed > 0 {
        return Err(format!("{failed} of {} agents not {verb}", targets.len()));
    }
    Ok(())
}

/// The `answer` property of a Pi dialog's form.
fn answer_schema(body: &Value) -> &Value {
    &body["requestedSchema"]["properties"]["answer"]
}

/// One readable line per transcript entry.
fn entry_line(u: &Value) -> Option<String> {
    let text = || u["content"]["text"].as_str().unwrap_or("").to_owned();
    Some(match u["sessionUpdate"].as_str()? {
        "user_message_chunk" => format!("> {}", text()),
        "agent_message_chunk" => text(),
        "agent_thought_chunk" => format!("(thinking) {}", text()),
        "tool_call" => format!(
            "  {} [{}]",
            u["title"].as_str().unwrap_or("tool"),
            u["status"].as_str().unwrap_or("pending")
        ),
        "notice" => format!("! {}", u["title"].as_str().unwrap_or("")),
        "compaction_update" => "-- compacted --".into(),
        _ => return None,
    })
}
