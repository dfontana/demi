//! Owner-only creation of a planning lead. It enters the ordinary admission
//! FIFO, but never the director's harness or the dispatch placement resolver.
use super::*;
use crate::registry::TxError;
use demi_protocol::agent::SpawnSpec;
use demi_protocol::daemon::SendMode;
use demi_protocol::project::{ProjectCreateParams, ProjectCreated};

#[cfg(test)]
mod tests;

impl Daemon {
    pub(crate) async fn create_lightweight_project(
        self: &Arc<Self>,
        p: ProjectCreateParams,
    ) -> std::result::Result<ProjectCreated, TxError> {
        let (created, inserted) = {
            // Recreate must not stop the old director while a new owner-held
            // branch is being born under it. No async work under admission.
            let _root = self.director_lock.lock().await;
            let _gate = self.admission.lock().unwrap();
            // Confirm the exact historical operation, even if today's
            // profile or state root would refuse a new project.
            if let Some(receipt) = self.reg.replayed_lightweight_create(&p)? {
                return Ok(receipt);
            }
            self.require_open().map_err(TxError::Refused)?;
            self.validate_lightweight_opening(&p.text)
                .map_err(TxError::Refused)?;
            self.check_planning_parent().map_err(TxError::Refused)?;
            let id = AgentId(ulid());
            let parent = self.cfg.paths.agent_dir(&id);
            match parent.symlink_metadata() {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("check planning directory: {error}").into()),
                Ok(_) => return Err("the new planning directory is already in use".into()),
            }
            let cwd = parent.join("planning");
            let model = self.cfg.defaults.model.clone();
            let thinking = self.cfg.defaults.thinking.clone();
            let harness = self.cfg.harness.id();
            let parent_id = Some(p.director_id.clone());
            let spec = SpawnSpec {
                // This is owner input, not a dispatch task to reconstruct at
                // launch zero. Unsent input is kept by the ordinary queue.
                task: None,
                name: None,
                role: Role::Worker,
                parent_id: parent_id.clone(),
                origin: Some(Origin::Human),
                harness: Some(harness.clone()),
                model: model.clone(),
                thinking,
                tools: None,
                cwd: cwd.clone(),
                workspace: None,
                mcp: None,
                env: Default::default(),
                limits: None,
                no_queue: false,
            };
            let mut rec = AgentRecord {
                session_ref: self.cfg.harness.new_session(&id),
                id,
                name: String::new(),
                role: Role::Worker,
                parent_id,
                depth: 1,
                harness,
                model,
                cwd,
                workspace_id: None,
                lifecycle: Lifecycle::Queued,
                run_status: RunStatus::Starting,
                last_status_before_interrupt: None,
                usage: None,
                stop_intent: None,
                spec,
                created_at: now(),
            };
            let intent = LaunchIntent {
                prompt: Some(Prompt {
                    text: p.text.clone(),
                    mode: SendMode::Auto,
                    origin: Origin::Human,
                }),
                followups: Vec::new(),
            };
            self.reg.insert_lightweight_project(
                &p,
                &mut rec,
                &intent,
                self.cfg.limits.current().max_depth,
            )?
        };
        if inserted {
            self.publish_row(&created.lead_id);
            self.drain_queue();
        }
        Ok(created)
    }

    fn validate_lightweight_opening(&self, text: &str) -> Result<()> {
        if !self.cfg.harness.supports_lightweight() {
            return Err("the configured harness has no restricted planning profile".into());
        }
        let trimmed = text.trim();
        if trimmed.is_empty() || text.len() > demi_protocol::topics::MAX_TOPIC_TEXT_BYTES {
            return Err("start a project with a nonblank prompt of at most 64 KiB".into());
        }
        let built_in_command = trimmed
            .strip_prefix('/')
            .and_then(|rest| rest.split_ascii_whitespace().next())
            .is_some_and(|name| {
                self.cfg
                    .harness
                    .builtin_commands()
                    .iter()
                    .any(|command| command.name == name)
            });
        if trimmed.starts_with('!') || built_in_command {
            return Err("start a project with a prompt, not a command".into());
        }
        Ok(())
    }

    fn check_planning_parent(&self) -> Result<()> {
        // Daemon startup prepares state/agents. Follow the owner's configured
        // state path (including XDG symlinks) but not a repository ancestor.
        // Do not allocate anything yet: this is a pre-effect check.
        let root = self.cfg.paths.state.join("agents");
        let resolved = root
            .canonicalize()
            .map_err(ctx("verify planning state directory"))?;
        if !resolved.is_dir() {
            return Err("the planning state directory is not a directory".into());
        }
        check_outside_repository(&resolved)
    }

    /// The planning cwd is an empty, private application directory (not a
    /// code checkout). Never fall back to the director's cwd, the daemon's
    /// cwd, HOME or an old managed checkout if it stops matching.
    pub(crate) fn prepare_planning_cwd(&self, rec: &AgentRecord) -> Result<()> {
        if !self.cfg.harness.supports_lightweight() {
            return Err("the configured harness has no restricted planning profile".into());
        }
        let parent = self.cfg.paths.agent_dir(&rec.id);
        let expected = parent.join("planning");
        if rec.cwd != expected
            || rec.spec.cwd != expected
            || !expected.is_absolute()
            || rec.workspace_id.is_some()
            || rec.spec.workspace.is_some()
        {
            return Err("lightweight lead has an invalid planning checkout registration".into());
        }
        self.check_planning_parent()?;
        crate::paths::private_dir(&parent)?;
        crate::paths::private_dir(&expected)?;
        let cwd = expected
            .canonicalize()
            .map_err(ctx("verify planning directory"))?;
        check_outside_repository(&cwd)
    }
}

fn check_outside_repository(cwd: &Path) -> Result<()> {
    for ancestor in cwd.ancestors() {
        for marker in [".jj", ".git"] {
            match ancestor.join(marker).symlink_metadata() {
                Ok(_) => {
                    return Err("lightweight lead planning directory is inside a repository".into());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("verify planning directory: {e}")),
            }
        }
    }
    Ok(())
}
