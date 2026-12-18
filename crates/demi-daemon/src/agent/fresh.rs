//! A Fresh command holds the actor mailbox across the old-writer cutoff and
//! commit. Before the commit, even shutdown output belongs to the old launch.
//! Afterwards only a new, promptless launch may use the new session path.

use super::control::PendingControl;
use super::launch::LaunchPrompts;
use super::{Actor, DIRECTOR_ATTACH_REFUSAL, PipeEvent, Ring, Stdio, Stopping, next_pipe};
use crate::admission::LaunchIntent;
use crate::paths::launch_json;
use crate::registry::AgentRecord;
use crate::util::{Result, ctx, private_dirs};
use crate::writer::{self, Proof};
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Idle;
use demi_protocol::agent::{HarnessId, Lifecycle, RunStatus, SessionRef};
use demi_protocol::conversation::{FreshParams, FreshResult};
use demi_protocol::daemon::StopMode;
use demi_protocol::ids::Cursor;
use demi_protocol::project::valid_project_model;
use serde::Deserialize;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use tokio::sync::oneshot;
use tokio::time::{Duration, Instant};

#[cfg(test)]
#[path = "fresh_tests.rs"]
mod tests;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const QUIT_TIMEOUT: Duration = Duration::from_secs(5);
const BUSY: &str = "the director still has active input, a turn, or an outstanding receipt; wait for it to settle before starting fresh";

#[derive(Debug, thiserror::Error)]
pub(crate) enum FreshError {
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    Unconfirmed(String),
}

#[derive(Default)]
pub(super) struct Sample {
    pub(super) model: Option<String>,
    pub(super) thinking: Option<String>,
    pub(super) session_file: Option<PathBuf>,
    pub(super) quiescent: bool,
}

/// Always derive from the *initial* reference, never by interpreting the
/// previous generation's suffix or by using a path supplied by the client.
pub(crate) fn conversation_session(initial: SessionRef, generation: u32) -> Result<SessionRef> {
    if generation == 0 {
        return Ok(initial);
    }
    let SessionRef::Pi { session_file } = initial else {
        return Err("fresh conversations require a Pi session".into());
    };
    let stem = session_file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|_| {
            session_file.is_absolute() && session_file.extension().is_some_and(|ext| ext == "jsonl")
        })
        .ok_or("invalid initial Pi session path")?;
    Ok(SessionRef::Pi {
        session_file: session_file.with_file_name(format!("{stem}.fresh-{generation}.jsonl")),
    })
}

fn pi_file(session: &SessionRef) -> Result<&Path> {
    match session {
        SessionRef::Pi { session_file } => Ok(session_file),
        _ => Err("fresh conversations require a Pi session".into()),
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!(
            "cannot check Pi session path {}: {err}",
            path.display()
        )),
    }
}

fn check_paths(old: &SessionRef, new: &SessionRef) -> Result<()> {
    let old = pi_file(old)?;
    let destination = pi_file(new)?;
    // Pi resolves `..` lexically before opening --session, which can name a
    // different file from the one the filesystem checks see through a symlink.
    if [old, destination]
        .iter()
        .any(|path| path.components().any(|part| part == Component::ParentDir))
    {
        return Err(
            "cannot start fresh: the Pi session path contains a '..' component (check XDG_DATA_HOME)"
                .into(),
        );
    }
    let dir = old.parent().ok_or("invalid Pi session directory")?;
    if destination == old || destination.parent() != Some(dir) {
        return Err(
            "new Pi session must be a separate file in this director's session directory".into(),
        );
    }
    require_blank_destination(new)?;
    if metadata(old)?.is_some_and(|meta| !meta.is_file()) {
        return Err("registered Pi session path is not a regular file".into());
    }
    Ok(())
}

fn check_session_directory(path: &Path) -> Result<()> {
    let dir = path.parent().ok_or("invalid Pi session directory")?;
    // Assert the Pi-managed collection and agent directory, not the user's
    // choice of XDG root (which may itself be mounted/symlinked).
    for parent in dir.parent().into_iter().chain([dir]) {
        if metadata(parent)?.is_some_and(|meta| !meta.is_dir()) {
            return Err("Pi session directory is not a real directory".into());
        }
    }
    Ok(())
}

pub(super) fn require_blank_destination(session: &SessionRef) -> Result<()> {
    let path = pi_file(session)?;
    check_session_directory(path)?;
    if metadata(path)?.is_some() {
        return Err(
            "the fresh Pi session path already exists; refusing to open or replace it".into(),
        );
    }
    Ok(())
}

pub(super) fn require_session_argv(rec: &AgentRecord, argv: &[String]) -> Result<()> {
    if !demi_adapters::pi::matches_headless_session(argv, pi_file(&rec.session_ref)?) {
        return Err("headless launch arguments do not match the registered Pi session".into());
    }
    Ok(())
}

impl Actor {
    /// Recheck a rotated binding on every later writer admission, including
    /// ordinary Send after startup failure and a native attach after restart.
    pub(super) fn check_conversation_writer(&self, rec: &AgentRecord) -> Result<bool> {
        if rec.parent_id.is_some() {
            return Ok(false);
        }
        let current = self.d.reg.conversation(&rec.id)?;
        if current.generation == 0 {
            return Ok(false);
        }
        let cfg = &self.d.cfg;
        cfg.harness.validate_conversation_launch()?;
        let expected = conversation_session(cfg.harness.new_session(&rec.id), current.generation)?;
        if expected != rec.session_ref {
            return Err("registered conversation does not match the director's Pi session".into());
        }
        let path = pi_file(&expected)?;
        check_session_directory(path)?;
        if metadata(path)?.is_some_and(|meta| !meta.is_file()) {
            return Err("the director's Pi session path is not a regular file".into());
        }
        Ok(true)
    }

    /// No shutdown intent or session mutation has been submitted at this
    /// point. A refusal here can safely carry positive no-effect evidence.
    async fn prepare_fresh(
        &mut self,
        params: &FreshParams,
    ) -> Result<(SessionRef, SessionRef, Sample)> {
        if params.id != self.id {
            return Err("fresh confirmation belongs to a different director".into());
        }
        let rec = self.record()?;
        let d = self.d.clone();
        let generation = params
            .expected
            .generation
            .checked_add(1)
            .ok_or("conversation generation exhausted")?;
        let initial = d.cfg.harness.new_session(&self.id);
        let old = conversation_session(initial.clone(), params.expected.generation)?;
        let new = conversation_session(initial, generation)?;
        {
            let _admission = d.admission.lock().unwrap();
            self.fresh_preflight(params, &old, &new)?;
            if self.conn.is_some() {
                self.verify_live_session(&rec)?;
            } else if d.writer_busy(&self.id)? {
                return Err("director has an unresolved writer; cannot start fresh".into());
            }
        }

        let sample = if self.conn.is_some() {
            let sample = self.fresh_state().await?;
            if !sample.quiescent
                || !self
                    .codec
                    .as_ref()
                    .is_some_and(|codec| codec.idle() == Idle::Confirmed)
            {
                return Err(
                    "Pi did not confirm that its turn, compaction and input queue are idle".into(),
                );
            }
            if sample.session_file.as_deref() != Some(pi_file(&old)?) {
                return Err("live Pi reported a different session file; cannot start fresh".into());
            }
            sample
        } else {
            // An explicitly configured selection is persisted. In this
            // daemon we may also have a last known effective selection.
            d.reg
                .row(&rec)
                .ok()
                .map_or_else(Sample::default, |row| Sample {
                    model: row.model,
                    thinking: row.thinking,
                    ..Sample::default()
                })
        };

        Ok((old, new, sample))
    }

    pub(super) async fn fresh(
        &mut self,
        params: &FreshParams,
    ) -> std::result::Result<FreshResult, FreshError> {
        use FreshError::{Refused, Unconfirmed};
        if let Some(receipt) = self.d.reg.fresh_receipt(params).map_err(Unconfirmed)? {
            return Ok(receipt);
        }
        let live = self.conn.is_some();
        let (old, new, sample) = self.prepare_fresh(params).await.map_err(Refused)?;
        let d = self.d.clone();
        {
            let _admission = d.admission.lock().unwrap();
            self.fresh_preflight(params, &old, &new).map_err(Refused)?;
            if live {
                self.verify_live_session(&self.record().map_err(Refused)?)
                    .map_err(Refused)?;
                // A crash here leaves an ordinary Park intent. Reconcile
                // never finishes the requested rotation or restarts Pi.
                d.reg
                    .set_stop_intent(&self.id, Some(StopMode::Park))
                    .map_err(Unconfirmed)?;
                self.close_fresh_input();
            }
        }
        // Once the old writer might have stopped or SQLite tried a commit,
        // a failure is not proof this request had no effect.
        self.commit_fresh(params, old, new, sample)
            .await
            .map_err(Unconfirmed)
    }

    async fn commit_fresh(
        &mut self,
        params: &FreshParams,
        old: SessionRef,
        new: SessionRef,
        sample: Sample,
    ) -> Result<FreshResult> {
        let d = self.d.clone();
        if self.conn.is_some() {
            self.finish_fresh_shutdown()
                .await
                .map_err(|reason| format!("{reason}; check the previous writer's status"))?;
        }
        let mut receipt = {
            let _admission = d.admission.lock().unwrap();
            self.fresh_preflight(params, &old, &new)?;
            let dir = d.cfg.paths.agent_dir(&self.id);
            private_dirs(&dir)?;
            // Keep the common lock through the transaction. A dead guard's
            // unlocked file without its exact proof cannot pass `acquire`.
            let _writer = writer::acquire(&dir).map_err(ctx("verify stopped director writer"))?;
            check_paths(&old, &new)?;
            d.reg.rotate_conversation(params, &old, &new)?
        };
        self.reset_conversation(params.expected.launch, params.expected.launch + 1);
        d.publish_row(&self.id);

        if let Err(error) = self.start_fresh_writer(&new, sample).await {
            receipt.startup_notice = Some(error);
        }
        Ok(receipt)
    }

    fn fresh_preflight(
        &self,
        params: &FreshParams,
        old: &SessionRef,
        new: &SessionRef,
    ) -> Result<()> {
        self.d.require_open()?;
        self.d.reg.check_fresh(params, old)?;
        self.d.cfg.harness.validate_conversation_launch()?;
        let rec = self.record()?;
        if !rec.is_root_director()
            || rec.harness != HarnessId::Pi
            || self.d.cfg.harness.id() != HarnessId::Pi
        {
            return Err("fresh conversations require a root Pi director".into());
        }
        if self.launch != params.expected.launch || rec.session_ref != *old {
            return Err("director writer changed while checking the fresh confirmation".into());
        }
        let runtime = self.runtime();
        if runtime.active_lease || runtime.awaiting_hydrate || rec.lifecycle == Lifecycle::Attached
        {
            return Err(DIRECTOR_ATTACH_REFUSAL.into());
        }
        if self.panel_fenced() {
            return Err(
                "resolve the director's outstanding panel job before starting fresh".into(),
            );
        }
        if self.stopping.is_some()
            || self.transport_error.is_some()
            || runtime.input_or_driver_busy()
            || runtime.native_dialog
            || runtime.compaction_queued
            || self.receipts.outstanding()
            || !self.pending_prompts.is_empty()
            || self.opening_input.iter().any(Option::is_some)
            || self.launch_coordination.is_some()
            || self.d.deliveries.waiting(&self.id)
        {
            return Err(BUSY.into());
        }
        if self.conn.is_some() {
            if rec.lifecycle != Lifecycle::Running
                || self.status.is_working()
                || !self.rpc_live.load(Ordering::Relaxed)
                || !self.conn.as_ref().is_some_and(Stdio::accepts_input)
            {
                return Err(BUSY.into());
            }
        } else if matches!(
            rec.lifecycle,
            Lifecycle::Running | Lifecycle::Queued | Lifecycle::Starting
        ) {
            return Err("the director's writer is starting or not yet settled".into());
        }
        check_paths(old, new)
    }

    fn verify_live_session(&self, rec: &AgentRecord) -> Result<()> {
        let dir = self.d.cfg.paths.agent_dir(&self.id);
        let generation = format!("headless-{}", self.launch);
        if self.launch == 0
            || writer::active_generation(&dir)
                .map_err(ctx("read headless writer fence"))?
                .as_ref()
                != Some(&generation)
            || !writer::held(&dir).map_err(ctx("read headless writer lock"))?
            || writer::proof(&dir, &generation)
                .map_err(ctx("read headless writer proof"))?
                .is_some()
        {
            return Err(
                "live director does not own the expected headless writer generation".into(),
            );
        }
        #[derive(Deserialize)]
        struct Manifest {
            argv: Vec<String>,
            cwd: PathBuf,
        }
        let raw = writer::read_bounded(&dir.join(launch_json(self.launch)), 1 << 20)
            .map_err(ctx("read headless launch manifest"))?
            .ok_or("missing headless launch manifest")?;
        let manifest: Manifest =
            serde_json::from_str(&raw).map_err(ctx("read headless launch manifest"))?;
        if manifest.cwd != rec.cwd {
            return Err("headless launch manifest does not match the director's cwd".into());
        }
        require_session_argv(rec, &manifest.argv)
    }

    async fn fresh_state(&mut self) -> Result<Sample> {
        let (reply, mut receipt) = oneshot::channel();
        self.write_control(HarnessCommand::GetState, PendingControl::FreshState(reply))
            .await?;
        let mut shutdown = self.d.shutdown_signal();
        let deadline = Instant::now() + PROBE_TIMEOUT;
        let result = loop {
            tokio::select! {
                biased;
                () = async { let _ = shutdown.wait_for(|closing| *closing).await; } => break Err("demid is shutting down".into()),
                state = &mut receipt => break state.map_err(|_| "lost Pi state receipt".to_owned())?,
                _ = tokio::time::sleep_until(deadline) => break Err("timed out checking whether Pi is idle".into()),
                event = next_pipe(&mut self.conn) => self.pipe_event(event).await,
            }
        };
        // This is a read-only probe. Its missing/late reply cannot strand
        // the actor's mutation lane or confirm a later Fresh command.
        self.receipts
            .controls
            .retain(|_, control| !matches!(control, PendingControl::FreshState(_)));
        result
    }

    pub(super) async fn confirm_fresh_startup(&mut self, session: &SessionRef) -> Result<()> {
        let sample = self
            .fresh_state()
            .await
            .map_err(|error| format!("fresh Pi writer could not confirm startup: {error}"))?;
        if !self.conn.as_ref().is_some_and(Stdio::accepts_input) || self.transport_error.is_some() {
            return Err("fresh Pi writer exited during startup".into());
        }
        if sample.session_file.as_deref() != Some(pi_file(session)?) {
            return Err("fresh Pi writer reported a different session file".into());
        }
        self.d.require_open()
    }

    fn close_fresh_input(&mut self) {
        self.rpc_live.store(false, Ordering::Relaxed);
        self.fresh_drain = Some(false);
        self.stopping = Some(Stopping {
            mode: StopMode::Park,
            replies: Vec::new(),
            tree_park_reply: None,
            deadline: Instant::now() + QUIT_TIMEOUT,
            escalated: true,
            terminal_lifecycle: None,
        });
        self.conn
            .as_mut()
            .expect("checked live writer")
            .close_input();
    }

    async fn finish_fresh_shutdown(&mut self) -> Result<()> {
        let mut shutdown = self.d.shutdown_signal();
        let deadline = Instant::now() + QUIT_TIMEOUT;
        let mut success = false;
        let mut complete = true;
        let result: Result<()> = loop {
            if self.conn.is_none() {
                break Ok(());
            }
            tokio::select! {
                biased;
                () = async { let _ = shutdown.wait_for(|closing| *closing).await; } => break Err("demid is shutting down".into()),
                _ = tokio::time::sleep_until(deadline) => {
                    // Clean up this old writer through the normal guard,
                    // but a timeout is not evidence permitting rotation.
                    self.stop_writer();
                    break Err("Pi did not shut down cleanly after stdin closed; the conversation was not replaced".into());
                }
                event = next_pipe(&mut self.conn) => {
                    match &event {
                        PipeEvent::Reaped(Ok(status)) => success = status.success(),
                        PipeEvent::Output(Err(_)) | PipeEvent::DrainTimeout => complete = false,
                        _ => (),
                    }
                    self.pipe_event(event).await;
                    complete &= self.transport_error.is_none();
                }
            }
        };
        let late = self.fresh_drain.take() == Some(true);
        result?;
        let dir = self.d.cfg.paths.agent_dir(&self.id);
        if !success
            || !complete
            || writer::proof(&dir, &format!("headless-{}", self.launch))
                .map_err(ctx("verify old writer reap"))?
                != Some(Proof::Reaped)
            || self.d.writer_busy(&self.id)?
        {
            return Err("previous Pi writer did not prove a clean shutdown; the conversation was not replaced".into());
        }
        if late {
            return Err("the old Pi produced new work during shutdown; review its conversation before starting fresh".into());
        }
        Ok(())
    }

    pub(super) fn set_conversation_floor(&mut self, first_launch: u32) {
        let floor = Cursor {
            launch: first_launch,
            seq: 0,
            idx: 0,
        };
        self.cursor = Some(floor);
        *self.ring.lock().unwrap() = Ring::starting_after(Some(floor));
    }

    fn reset_conversation(&mut self, last_launch: u32, first_launch: u32) {
        let mut next = Self::new(self.d.clone(), self.id.clone(), self.ring.clone());
        next.launch = last_launch;
        next.status = RunStatus::Idle;
        next.notification_busy = self.notification_busy.clone();
        next.delivery_hold = self.delivery_hold.clone();
        next.rpc_live = self.rpc_live.clone();
        next.rpc_live.store(false, Ordering::Relaxed);
        next.notification_restored = self.notification_restored.clone();
        next.set_conversation_floor(first_launch);
        *self = next;
    }

    async fn start_fresh_writer(&mut self, session: &SessionRef, sample: Sample) -> Result<()> {
        let rec = self.record()?;
        let repo = self.d.writer_repo(&rec).await?;
        let model = sample
            .model
            .as_deref()
            .filter(|model| valid_project_model(model));
        let thinking = sample
            .thinking
            .as_deref()
            .filter(|level| self.d.cfg.harness.validate_thinking(level).is_ok());
        {
            let _admission = self.d.admission.lock().unwrap();
            self.d.require_open()?;
            if model.is_some() || thinking.is_some() {
                self.d.reg.set_launch_selection(&self.id, model, thinking)?;
            }
            let primary = self
                .d
                .reg
                .primary_director()?
                .is_some_and(|dir| dir.id == self.id);
            if !primary && (!self.d.reg.queue()?.is_empty() || !self.d.capacity(repo.as_deref())?) {
                return Err(
                    "no launch slot available; send when ready to start the new conversation"
                        .into(),
                );
            }
            if rec.session_ref != *session || self.d.writer_busy(&self.id)? {
                return Err("fresh Pi session is no longer clear for startup".into());
            }
            require_blank_destination(session)?;
            // An immediate, input-free launch reservation, not a durable
            // queue item for unattended retry after a daemon restart.
            self.d
                .reg
                .schedule(&self.id, repo.as_deref(), None, false)?;
        }
        self.d.publish_row(&self.id);
        if let Err(error) = self
            .execute_launch(LaunchIntent::default(), LaunchPrompts::Fresh)
            .await
        {
            self.fail(error.clone());
            return Err(error);
        }
        Ok(())
    }
}
