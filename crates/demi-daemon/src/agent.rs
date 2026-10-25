//! One task per agent (DESIGN §4). It owns the current launch's codec and
//! shim connection, decodes every log record (both directions) into events,
//! folds them into the transcript and registry, and publishes them.
//!
//! All state comes from the shim log. After a daemon restart the actor
//! replays each launch from seq 1 through a fresh codec; registry writes
//! are idempotent and side actions (stats requests, closing stdin) only
//! happen for records past the persisted `last_seq`.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use demi_adapters::command::AgentCommand;
use demi_adapters::pi::{Decoded, PiCodec};
use demi_protocol::agent::{Lifecycle, RunStatus, SessionRef, StopReason, WorkspaceReq};
use demi_protocol::daemon::{Disposition, Notification, SendMode, StopMode, TranscriptResult};
use demi_protocol::event::{AgentEvent, EventEnvelope};
use demi_protocol::ids::{AgentId, Cursor, Timestamp, WorkspaceId};
use demi_protocol::interaction::InteractionResponse;
use demi_protocol::transcript::Transcript;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::daemon::Daemon;
use crate::registry::{AgentRecord, WorkspaceRecord};
use crate::shim::{self, Dir, Record, ShimConn, ShimMsg};
use crate::util::{Result, ctx, now};
use crate::workspace;

/// Events kept in memory per agent for `events.subscribe{since}`.
const RING: usize = 10_000;
/// How long a park waits for the turn to settle before closing stdin anyway.
const PARK_GRACE: Duration = Duration::from_secs(10);
const KILL_GRACE: Duration = Duration::from_secs(5);
/// A park found under way after a restart closes stdin this soon.
const RESTORED_STOP: Duration = Duration::from_secs(1);
/// How long a lost connection to a live shim is retried.
const RECONNECT: Duration = Duration::from_secs(5);

pub enum Cmd {
    Send {
        text: String,
        mode: SendMode,
        reply: oneshot::Sender<Result<Disposition>>,
    },
    Interrupt {
        reply: oneshot::Sender<Result<()>>,
    },
    Respond {
        native_id: String,
        response: InteractionResponse,
        reply: oneshot::Sender<Result<()>>,
    },
    Stop {
        mode: StopMode,
        reply: oneshot::Sender<Result<()>>,
    },
    Resume {
        reply: oneshot::Sender<Result<()>>,
    },
    Transcript {
        reply: oneshot::Sender<TranscriptResult>,
    },
}

/// How the actor begins.
pub enum Boot {
    /// A freshly spawned agent: prepare the workspace, launch, send the task.
    New { task: Option<String> },
    /// After a daemon restart. `live`: the last launch's shim still runs.
    Restore { live: bool },
}

#[derive(Default)]
pub struct Ring {
    events: VecDeque<EventEnvelope>,
}

impl Ring {
    fn push(&mut self, e: EventEnvelope) {
        if self.events.len() == RING {
            self.events.pop_front();
        }
        self.events.push_back(e);
    }

    /// Events after `c`. Older history than the ring holds is not replayed
    /// (clients reload with `transcript.get`).
    pub fn after(&self, c: Cursor) -> Vec<EventEnvelope> {
        self.events
            .iter()
            .filter(|e| e.cursor > c)
            .cloned()
            .collect()
    }
}

#[derive(Clone)]
pub struct Handle {
    pub tx: mpsc::UnboundedSender<Cmd>,
    pub ring: Arc<Mutex<Ring>>,
}

pub fn start(d: Arc<Daemon>, id: AgentId, boot: Boot) -> Handle {
    let (tx, rx) = mpsc::unbounded_channel();
    let ring = Arc::new(Mutex::new(Ring::default()));
    let actor = Actor {
        d,
        id,
        launch: 0,
        codec: None,
        conn: None,
        transcript: Transcript::default(),
        cursor: None,
        last_seq: 0,
        last_at: None,
        replay_until: 0,
        ring: ring.clone(),
        status: RunStatus::Starting,
        stopping: None,
        answered: HashSet::new(),
        want_stats: false,
        pending: VecDeque::new(),
        tick_for: None,
    };
    tokio::spawn(actor.run(rx, boot));
    Handle { tx, ring }
}

struct Stopping {
    mode: StopMode,
    replies: Vec<oneshot::Sender<Result<()>>>,
    deadline: Instant,
    /// stdin closed (park) or SIGTERM sent (kill).
    escalated: bool,
}

struct Actor {
    d: Arc<Daemon>,
    id: AgentId,
    /// The current (or last) launch number; 0 before the first.
    launch: u32,
    codec: Option<PiCodec>,
    conn: Option<ShimConn>,
    transcript: Transcript,
    cursor: Option<Cursor>,
    last_seq: u64,
    last_at: Option<Timestamp>,
    /// Records up to here were handled by an earlier daemon.
    replay_until: u64,
    ring: Arc<Mutex<Ring>>,
    status: RunStatus,
    stopping: Option<Stopping>,
    /// Native ids answered but not yet read back from the log.
    answered: HashSet<String>,
    want_stats: bool,
    /// One entry per shim request awaiting its reply, in order: the native
    /// id for an answer's write, so a refused write un-answers it.
    pending: VecDeque<Option<String>>,
    /// The dialog deadline a `tick` was already requested for.
    tick_for: Option<Timestamp>,
}

async fn next_msg(conn: &mut Option<ShimConn>) -> ShimMsg {
    match conn {
        Some(c) => c.recv().await,
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

fn instant_of(t: Timestamp) -> Instant {
    Instant::now() + Duration::from_millis(t.0.saturating_sub(now().0))
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Cmd>, boot: Boot) {
        match boot {
            Boot::New { task } => {
                if let Err(e) = self.start_new(task).await {
                    self.fail(e);
                }
            }
            Boot::Restore { live } => {
                if let Err(e) = self.restore(live).await {
                    self.fail(e);
                }
            }
        }
        loop {
            // Until the replay of a live launch has caught up, the codec's
            // state is partial: commands wait, and so do dialog timers.
            let caught_up = self.caught_up();
            let deadline = self
                .codec
                .as_ref()
                .and_then(PiCodec::next_deadline)
                .filter(|d| caught_up && self.conn.is_some() && self.tick_for != Some(*d));
            let stop_due = self.stopping.as_ref().map(|s| s.deadline);
            tokio::select! {
                cmd = rx.recv(), if caught_up => match cmd {
                    Some(c) => self.command(c).await,
                    None => break,
                },
                msg = next_msg(&mut self.conn) => self.shim_msg(msg).await,
                () = sleep_until(deadline.map(instant_of)) => {
                    // Expiry must have a place in the log, so a replay
                    // expires the dialog at the same point: ask for a tick.
                    self.tick_for = deadline;
                    self.req(json!({"op": "tick"}), None).await;
                }
                () = sleep_until(stop_due) => self.stop_timeout().await,
            }
        }
    }

    fn caught_up(&self) -> bool {
        self.conn.is_none() || self.last_seq >= self.replay_until
    }

    /// Sends a shim request; `tag` marks an answer's write.
    async fn req(&mut self, v: serde_json::Value, tag: Option<String>) -> bool {
        let Some(c) = self.conn.as_mut() else {
            return false;
        };
        match c.request(v).await {
            Ok(()) => {
                self.pending.push_back(tag);
                true
            }
            Err(e) => {
                eprintln!("demid: {}: {e}", self.id);
                false
            }
        }
    }

    /// Persists (or clears) why the agent is being stopped, so a restarted
    /// daemon finishes the job and labels the exit right.
    fn persist_stop(&self, mode: Option<StopMode>) {
        if let Err(e) = self.d.reg.set_stop_intent(&self.id, mode) {
            eprintln!("demid: {}: {e}", self.id);
        }
    }

    fn record(&self) -> Result<AgentRecord> {
        self.d
            .reg
            .agent(&self.id)?
            .ok_or_else(|| format!("unknown agent {}", self.id))
    }

    fn set_lifecycle(&self, l: Lifecycle) {
        if let Err(e) = self.d.reg.set_lifecycle(&self.id, &l) {
            eprintln!("demid: {}: {e}", self.id);
        }
        self.d.publish_row(&self.id);
    }

    fn fail(&mut self, e: String) {
        eprintln!("demid: {}: {e}", self.id);
        self.set_lifecycle(Lifecycle::Failed { message: e });
    }

    // ---- launching ------------------------------------------------------

    async fn start_new(&mut self, task: Option<String>) -> Result<()> {
        let rec = self.record()?;
        match &rec.spec.workspace {
            Some(WorkspaceReq::Isolated { base }) => {
                self.create_workspace(&rec, base.clone()).await?
            }
            Some(WorkspaceReq::Join { workspace_id }) => {
                let ws = self
                    .d
                    .reg
                    .workspace(workspace_id)?
                    .ok_or_else(|| format!("unknown workspace {workspace_id}"))?;
                self.d.reg.set_cwd(&self.id, &ws.path, Some(workspace_id))?;
            }
            Some(WorkspaceReq::Shared) | None => {}
        }
        self.launch().await?;
        if let Some(text) = task {
            self.write_cmd(AgentCommand::Send {
                text,
                mode: SendMode::Auto,
            })
            .await?;
        }
        Ok(())
    }

    /// Intent first: the workspace row and the agent's new cwd are written
    /// before `jj workspace add` runs.
    async fn create_workspace(&mut self, rec: &AgentRecord, base: Option<String>) -> Result<()> {
        let jj = self.d.cfg.jj.clone();
        let cwd = rec.cwd.clone();
        let repo = tokio::task::spawn_blocking(move || jj.repo_root(&cwd))
            .await
            .map_err(ctx("jj"))?
            .map_err(|e| e.to_string())?;
        let ws_id = WorkspaceId(self.id.0.to_lowercase());
        let plan = workspace::plan(
            &self.d.cfg.paths.workspaces(),
            &repo,
            &ws_id.0,
            base.as_deref(),
        );
        self.d.reg.insert_workspace(&WorkspaceRecord {
            id: ws_id.clone(),
            repo_root: repo,
            path: plan.path.clone(),
            jj_name: plan.name.clone(),
            base: plan.base.clone(),
            base_commit: None,
            colocated: None,
            state: "creating".into(),
        })?;
        self.d.reg.set_cwd(&self.id, &plan.path, Some(&ws_id))?;
        let jj = self.d.cfg.jj.clone();
        let created = tokio::task::spawn_blocking(move || jj.create(&plan))
            .await
            .map_err(ctx("jj"))?;
        match created {
            Ok(c) => self
                .d
                .reg
                .set_workspace_created(&ws_id, &c.base_commit, c.colocated),
            Err(e) => {
                self.d.reg.set_workspace_state(&ws_id, "failed")?;
                Err(format!("workspace: {e}"))
            }
        }
    }

    /// Starts launch n+1 under a new shim and begins reading its log.
    async fn launch(&mut self) -> Result<()> {
        let rec = self.record()?;
        let cfg = &self.d.cfg;
        let SessionRef::Pi { session_file } = &rec.session_ref else {
            return Err("only Pi agents are supported in M1".into());
        };
        let session_dir = session_file.parent().ok_or("bad session path")?.to_owned();
        let agent_dir = cfg.paths.agent_dir(&self.id);
        crate::daemon::private_dirs(&agent_dir)?;
        std::fs::create_dir_all(&session_dir).map_err(ctx("pi session dir"))?;

        let n = self.launch + 1;
        let mut argv = cfg.pi.clone();
        argv.extend(["--mode".into(), "rpc".into(), "--session".into()]);
        argv.push(session_file.to_string_lossy().into_owned());
        argv.push("--session-dir".into());
        argv.push(session_dir.to_string_lossy().into_owned());
        if let Some(m) = &rec.model {
            argv.extend(["--model".into(), m.clone()]);
        }
        let mut env: Vec<(String, String)> = vec![
            ("DEMI_AGENT_ID".into(), self.id.0.clone()),
            ("DEMI_DEPTH".into(), rec.depth.to_string()),
            (
                "DEMI_SOCKET".into(),
                cfg.paths.socket().to_string_lossy().into_owned(),
            ),
            ("DEMI_HEADLESS".into(), "1".into()),
            (
                "DEMI_RUNTIME_DIR".into(),
                cfg.paths.runtime.to_string_lossy().into_owned(),
            ),
        ];
        if let Some(p) = &rec.parent_id {
            env.push(("DEMI_PARENT_ID".into(), p.0.clone()));
        }
        env.extend(rec.spec.env.iter().map(|(k, v)| (k.clone(), v.clone())));
        let manifest = json!({
            "argv": argv,
            "env": env.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            "cwd": rec.cwd,
        });
        std::fs::write(
            agent_dir.join(format!("launch.{n}.json")),
            format!("{manifest}\n"),
        )
        .map_err(ctx("launch manifest"))?;

        if shim::alive(&agent_dir) {
            return Err("the agent's previous shim is still running".into());
        }
        // Claim the launch number first, so a failure below never makes the
        // next attempt reuse it. The socket path is fixed, so record it too.
        self.d.reg.insert_launch(&self.id, n)?;
        self.launch = n;
        self.codec = None;
        self.conn = None;
        self.pending.clear();
        let sock = cfg
            .paths
            .runtime
            .join("s")
            .join(format!("{}.sock", self.id));
        self.d.reg.set_launch_shim(&self.id, n, &sock, 0, 0)?;
        let (shim_cmd, id, cwd) = (cfg.shim.clone(), self.id.0.clone(), rec.cwd.clone());
        let dir = agent_dir.clone();
        let ready = tokio::task::spawn_blocking(move || {
            shim::spawn(&shim::Launch {
                shim: &shim_cmd,
                agent_dir: &dir,
                id: &id,
                n,
                cwd: &cwd,
                argv: &argv,
                env: &env,
            })
        })
        .await
        .map_err(ctx("shim"))?;
        let ready = match ready {
            Ok(r) => r,
            Err(e) => {
                let _ = self
                    .d
                    .reg
                    .set_launch_exit(&self.id, n, &json!({"error": e}));
                return Err(e);
            }
        };
        let connected = async {
            self.d.reg.set_launch_shim(
                &self.id,
                n,
                &ready.sock,
                ready.shim_pid,
                ready.child_pid,
            )?;
            let mut conn = ShimConn::connect(&ready.sock).await?;
            conn.request(json!({"op": "read", "from": 1})).await?;
            Ok::<_, String>(conn)
        }
        .await;
        let conn = match connected {
            Ok(c) => c,
            Err(e) => {
                // Don't leave a harness running that nobody reads.
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(ready.shim_pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(ready.child_pid),
                    nix::sys::signal::Signal::SIGTERM,
                );
                let _ = self
                    .d
                    .reg
                    .set_launch_exit(&self.id, n, &json!({"error": e}));
                return Err(e);
            }
        };
        self.codec = Some(PiCodec::new(self.id.clone(), n, self.id.0.clone(), rec.cwd));
        self.conn = Some(conn);
        self.pending.push_back(None);
        self.last_seq = 0;
        self.replay_until = 0;
        self.status = RunStatus::Starting;
        self.d.reg.set_status(&self.id, RunStatus::Starting)?;
        self.set_lifecycle(Lifecycle::Running);
        Ok(())
    }

    /// Rebuilds state after a daemon restart: finished launches from their
    /// log files, then the live launch through its shim from seq 1.
    async fn restore(&mut self, live: bool) -> Result<()> {
        let rec = self.record()?;
        let launches = self.d.reg.launches(&self.id)?;
        let agent_dir = self.d.cfg.paths.agent_dir(&self.id);
        let last = launches.last().map(|l| l.n);
        for l in &launches {
            self.launch = l.n;
            self.codec = Some(PiCodec::new(
                self.id.clone(),
                l.n,
                self.id.0.clone(),
                rec.cwd.clone(),
            ));
            self.last_seq = 0;
            if live && Some(l.n) == last {
                let sock = l.shim_sock.clone().unwrap_or_else(|| {
                    self.d
                        .cfg
                        .paths
                        .runtime
                        .join("s")
                        .join(format!("{}.sock", self.id))
                });
                let mut conn = ShimConn::connect(&sock).await?;
                conn.request(json!({"op": "read", "from": 1})).await?;
                self.conn = Some(conn);
                self.pending.push_back(None);
                self.replay_until = l.last_seq;
                self.status = rec.run_status;
                // Finish a stop that was under way when demid went down.
                if let Some(mode) = rec.stop_intent {
                    self.stopping = Some(Stopping {
                        mode,
                        replies: Vec::new(),
                        deadline: Instant::now() + RESTORED_STOP,
                        escalated: mode == StopMode::Kill,
                    });
                }
                return Ok(());
            }
            self.replay_until = u64::MAX;
            let path = agent_dir.join(format!("events.{}.log", l.n));
            for r in tokio::task::block_in_place(|| shim::read_log(&path))? {
                self.on_record(r).await;
            }
            self.finish_launch();
        }
        Ok(())
    }

    // ---- commands -------------------------------------------------------

    async fn command(&mut self, c: Cmd) {
        match c {
            Cmd::Send { text, mode, reply } => {
                let _ = reply.send(self.send(text, mode).await);
            }
            Cmd::Interrupt { reply } => {
                let _ = reply.send(self.write_cmd(AgentCommand::Interrupt).await);
            }
            Cmd::Respond {
                native_id,
                response,
                reply,
            } => {
                let r = if self.answered.contains(&native_id) {
                    Err("already answered".into())
                } else {
                    let tag = Some(native_id.clone());
                    self.write_tagged(
                        AgentCommand::Respond {
                            native_id: native_id.clone(),
                            response,
                        },
                        tag,
                    )
                    .await
                };
                if r.is_ok() {
                    self.answered.insert(native_id);
                }
                let _ = reply.send(r);
            }
            Cmd::Stop { mode, reply } => self.stop(mode, reply).await,
            Cmd::Resume { reply } => {
                let _ = reply.send(self.resume().await);
            }
            Cmd::Transcript { reply } => {
                let _ = reply.send(TranscriptResult {
                    entries: self.transcript.entries().to_vec(),
                    cursor: self.cursor,
                });
            }
        }
    }

    async fn write_cmd(&mut self, cmd: AgentCommand) -> Result<()> {
        self.write_tagged(cmd, None).await
    }

    async fn write_tagged(&mut self, cmd: AgentCommand, tag: Option<String>) -> Result<()> {
        let (Some(codec), true) = (self.codec.as_mut(), self.conn.is_some()) else {
            return Err("the agent is not running".into());
        };
        let lines = codec.encode(&cmd).map_err(|e| e.to_string())?;
        for line in lines {
            if !self
                .req(json!({"op": "write", "line": line}), tag.clone())
                .await
            {
                return Err("the shim connection failed".into());
            }
        }
        Ok(())
    }

    async fn send(&mut self, text: String, mode: SendMode) -> Result<Disposition> {
        let mut disposition = Disposition::Sent;
        if self.conn.is_none() {
            match self.record()?.lifecycle {
                Lifecycle::Attached => return Err("the agent is attached".into()),
                Lifecycle::Queued | Lifecycle::Starting => {
                    return Err("the agent is still starting".into());
                }
                _ => {}
            }
            self.launch().await?;
            disposition = Disposition::Relaunched;
        }
        self.write_cmd(AgentCommand::Send { text, mode }).await?;
        Ok(disposition)
    }

    /// Relaunches a stopped agent. An agent cut off mid-turn gets the resume
    /// message (DESIGN §4 Resume); nothing is replayed.
    async fn resume(&mut self) -> Result<()> {
        if self.conn.is_some() {
            return Err("the agent is running".into());
        }
        let rec = self.record()?;
        if matches!(
            rec.lifecycle,
            Lifecycle::Attached | Lifecycle::Queued | Lifecycle::Starting
        ) {
            return Err("the agent is not stopped".into());
        }
        let mid_turn = rec.lifecycle == Lifecycle::Interrupted
            && matches!(
                rec.last_status_before_interrupt,
                Some(
                    RunStatus::Thinking
                        | RunStatus::Tool
                        | RunStatus::Compacting
                        | RunStatus::Retrying
                        | RunStatus::WaitingInput
                )
            );
        let when = self.last_at.unwrap_or(rec.created_at);
        self.launch().await?;
        self.d
            .reg
            .set_last_status_before_interrupt(&self.id, None)?;
        if mid_turn {
            let text = self
                .d
                .cfg
                .resume_message
                .replace("{reason}", "its process ended")
                .replace("{time}", &crate::util::iso8601(when));
            self.write_cmd(AgentCommand::Send {
                text,
                mode: SendMode::Auto,
            })
            .await?;
        }
        Ok(())
    }

    async fn stop(&mut self, mode: StopMode, reply: oneshot::Sender<Result<()>>) {
        if self.conn.is_none() {
            let _ = reply.send(Ok(()));
            return;
        }
        if let Some(s) = self.stopping.as_mut() {
            s.replies.push(reply);
            // A kill overrides a park in progress.
            if mode == StopMode::Kill && s.mode == StopMode::Park {
                s.mode = StopMode::Kill;
                s.escalated = true;
                s.deadline = Instant::now() + KILL_GRACE;
                self.persist_stop(Some(StopMode::Kill));
                self.signal("SIGTERM").await;
            }
            return;
        }
        self.persist_stop(Some(mode));
        let mut s = Stopping {
            mode,
            replies: vec![reply],
            deadline: Instant::now() + PARK_GRACE,
            escalated: false,
        };
        match mode {
            StopMode::Park => {
                let busy = self.status != RunStatus::Idle && self.status != RunStatus::Starting;
                let dialogs = self
                    .codec
                    .as_ref()
                    .is_some_and(|c| c.open_dialogs().next().is_some());
                if busy || dialogs {
                    let _ = self.write_cmd(AgentCommand::Interrupt).await;
                } else {
                    self.close_stdin().await;
                    s.escalated = true;
                }
            }
            StopMode::Kill => {
                self.signal("SIGTERM").await;
                s.escalated = true;
                s.deadline = Instant::now() + KILL_GRACE;
            }
        }
        self.stopping = Some(s);
    }

    async fn stop_timeout(&mut self) {
        let Some(s) = self.stopping.as_mut() else {
            return;
        };
        if s.escalated {
            s.deadline = Instant::now() + KILL_GRACE;
            self.signal("SIGKILL").await;
        } else {
            s.escalated = true;
            s.deadline = Instant::now() + PARK_GRACE;
            self.close_stdin().await;
        }
    }

    async fn close_stdin(&mut self) {
        self.req(json!({"op": "close_stdin"}), None).await;
    }

    async fn signal(&mut self, sig: &str) {
        self.req(json!({"op": "signal", "sig": sig, "group": true}), None)
            .await;
    }

    // ---- the log --------------------------------------------------------

    async fn shim_msg(&mut self, m: ShimMsg) {
        match m {
            ShimMsg::Record(r) => self.on_record(r).await,
            ShimMsg::Reply(v) => {
                let tag = self.pending.pop_front().flatten();
                if v["ok"] == false {
                    eprintln!("demid: {}: shim refused: {v}", self.id);
                    // The answer never reached the harness.
                    if let Some(native) = tag {
                        self.answered.remove(&native);
                    }
                }
            }
            ShimMsg::Exit(v) => self.exited(v).await,
            ShimMsg::Closed => self.lost().await,
        }
    }

    async fn on_record(&mut self, r: Record) {
        let Some(codec) = self.codec.as_mut() else {
            return;
        };
        let events: Vec<AgentEvent> = match r.dir {
            Dir::Out => codec
                .decode(&r.body, r.at)
                .into_iter()
                .filter_map(|d| match d {
                    Decoded::Event(e) => Some(e),
                    // Responses carry nothing the daemon needs yet; stats
                    // already arrive as `Usage` events.
                    Decoded::Response(_) => None,
                })
                .collect(),
            Dir::In => codec.decode_input(&r.body, r.at),
            Dir::Tick => {
                self.tick_for = None;
                codec.expire(r.at)
            }
        };
        let live = r.seq > self.replay_until;
        for (i, e) in events.into_iter().enumerate() {
            let cursor = Cursor {
                launch: self.launch,
                seq: r.seq,
                idx: i as u32,
            };
            self.emit(cursor, r.at, e, live);
        }
        self.last_seq = r.seq;
        self.last_at = Some(r.at);
        if live && let Err(e) = self.d.reg.set_last_seq(&self.id, self.launch, r.seq) {
            eprintln!("demid: {}: {e}", self.id);
        }
        if live {
            self.after_record().await;
        }
    }

    /// Follow-up actions once a live record is in.
    async fn after_record(&mut self) {
        if std::mem::take(&mut self.want_stats) {
            let _ = self.write_cmd(AgentCommand::GetStats).await;
        }
        let settled = self.status == RunStatus::Idle
            && self
                .codec
                .as_ref()
                .is_some_and(|c| c.open_dialogs().next().is_none());
        if settled
            && let Some(s) = self.stopping.as_mut()
            && s.mode == StopMode::Park
            && !s.escalated
        {
            s.escalated = true;
            s.deadline = Instant::now() + PARK_GRACE;
            self.close_stdin().await;
        }
    }

    /// The cursor for events that follow the last record's own events.
    fn next_cursor(&self) -> Cursor {
        match self.cursor {
            Some(c) if c.launch == self.launch && c.seq == self.last_seq => Cursor {
                idx: c.idx + 1,
                ..c
            },
            _ => Cursor {
                launch: self.launch,
                seq: self.last_seq,
                idx: 0,
            },
        }
    }

    fn emit(&mut self, cursor: Cursor, at: Timestamp, event: AgentEvent, live: bool) {
        let reg = &self.d.reg;
        let mut row = false;
        let r = match &event {
            AgentEvent::Update(u) => {
                self.transcript.apply(at, u);
                Ok(())
            }
            AgentEvent::Status { status, .. } => {
                if live && *status == RunStatus::Idle && self.status != RunStatus::Idle {
                    self.want_stats = true;
                }
                self.status = *status;
                row = true;
                reg.set_status(&self.id, *status)
            }
            AgentEvent::Usage(u) => {
                row = true;
                reg.set_usage(&self.id, u)
            }
            AgentEvent::InteractionOpen(req) => {
                row = true;
                reg.open_request(req, self.launch)
            }
            AgentEvent::InteractionClose {
                request_id,
                outcome,
            } => {
                if let Some(native) = request_id.0.rsplit('/').next() {
                    self.answered.remove(native);
                }
                row = true;
                reg.close_request(request_id, *outcome)
            }
            _ => Ok(()),
        };
        if let Err(e) = r {
            eprintln!("demid: {}: {e}", self.id);
        }
        self.cursor = Some(cursor);
        let env = EventEnvelope {
            agent_id: self.id.clone(),
            cursor,
            at,
            event,
        };
        self.ring.lock().unwrap().push(env.clone());
        // Replayed history goes to the ring only; subscribers that reconnect
        // after a restart ask for it with `since`.
        if live {
            let _ = self.d.bus.send(Notification::Event(env));
        }
        if row {
            self.d.publish_row(&self.id);
        }
    }

    /// The harness is gone: close what it left open.
    fn finish_launch(&mut self) {
        if let Some(mut codec) = self.codec.take() {
            let at = self.last_at.unwrap_or_else(now);
            for e in codec.finish() {
                let cursor = self.next_cursor();
                self.emit(cursor, at, e, false);
            }
        }
    }

    async fn exited(&mut self, info: serde_json::Value) {
        self.finish_launch();
        if let Err(e) = self.d.reg.set_launch_exit(&self.id, self.launch, &info) {
            eprintln!("demid: {}: {e}", self.id);
        }
        self.req(json!({"op": "ack_exit"}), None).await;
        self.conn = None;
        self.pending.clear();
        self.persist_stop(None);
        self.status = RunStatus::Idle;
        let _ = self.d.reg.set_status(&self.id, RunStatus::Idle);
        let lifecycle = match self.stopping.take() {
            Some(s) => {
                for r in s.replies {
                    let _ = r.send(Ok(()));
                }
                match s.mode {
                    StopMode::Park => Lifecycle::Parked,
                    StopMode::Kill => Lifecycle::Stopped(StopReason::User),
                }
            }
            None => Lifecycle::Exited,
        };
        self.set_lifecycle(lifecycle);
    }

    /// The connection dropped without an exit event. A shim that still
    /// holds its lock evicted us for another client: reconnect. A dead shim
    /// means the agent was interrupted.
    async fn lost(&mut self) {
        self.conn = None;
        self.pending.clear();
        let agent_dir = self.d.cfg.paths.agent_dir(&self.id);
        let sock = self
            .d
            .cfg
            .paths
            .runtime
            .join("s")
            .join(format!("{}.sock", self.id));
        let end = Instant::now() + RECONNECT;
        while shim::alive(&agent_dir) {
            if let Ok(mut c) = ShimConn::connect(&sock).await
                && c.request(json!({"op": "read", "from": self.last_seq + 1}))
                    .await
                    .is_ok()
            {
                self.conn = Some(c);
                self.pending.push_back(None);
                return;
            }
            if Instant::now() >= end {
                // Never mark a live harness interrupted: a resume would
                // start a second one on the same session.
                eprintln!("demid: {}: shim alive but unreachable", self.id);
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        // The shim is gone. Take in whatever it logged that we hadn't read.
        let log = agent_dir.join(format!("events.{}.log", self.launch));
        let rest: Vec<Record> = tokio::task::block_in_place(|| shim::read_log(&log))
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.seq > self.last_seq)
            .collect();
        for r in rest {
            self.on_record(r).await;
        }
        let exit_file = agent_dir.join(format!("exit.{}.json", self.launch));
        let exit = std::fs::read_to_string(&exit_file)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
        let had_exit = exit.is_some();
        if let Some(info) = exit {
            let _ = self.d.reg.set_launch_exit(&self.id, self.launch, &info);
        }
        let before = self.status;
        self.persist_stop(None);
        self.finish_launch();
        let stop = self.stopping.as_ref().map(|s| s.mode);
        if had_exit {
            self.set_lifecycle(match stop {
                Some(StopMode::Park) => Lifecycle::Parked,
                Some(StopMode::Kill) => Lifecycle::Stopped(StopReason::User),
                None => Lifecycle::Exited,
            });
        } else {
            let _ = self
                .d
                .reg
                .set_last_status_before_interrupt(&self.id, Some(before));
            self.set_lifecycle(Lifecycle::Interrupted);
        }
        for r in self.stopping.take().map(|s| s.replies).unwrap_or_default() {
            let _ = r.send(Ok(()));
        }
    }
}
