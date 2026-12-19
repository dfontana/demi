//! Owner-only creation of a planning lead. It enters the ordinary admission
//! FIFO, but never the director's harness or the dispatch placement resolver.
use super::*;
use crate::registry::TxError;
use crate::workspace::{BoardStore, ProjectRepository};
use demi_protocol::agent::SpawnSpec;
use demi_protocol::daemon::SendMode;
use demi_protocol::project::{
    ProjectCreateParams, ProjectCreated, ProjectLaunchOptions, valid_project_model,
};

#[cfg(test)]
mod tests;

impl Daemon {
    pub(crate) fn project_launch_options(
        &self,
        director_id: &AgentId,
    ) -> Result<ProjectLaunchOptions> {
        self.cfg.harness.validate_project_launch_options()?;
        let root = self
            .reg
            .agent(director_id)?
            .filter(|a| a.is_root_director() && a.depth == 0)
            .ok_or("the selected director is no longer available; reopen the project draft from its director")?;
        let default_model = self
            .reg
            .lightweight_default_model(&root)
            .or_else(|| self.cfg.defaults.model.clone());
        let default_thinking = root
            .spec
            .thinking
            .clone()
            .or_else(|| self.cfg.defaults.thinking.clone());
        let mut observed_models = Vec::new();
        if root.harness == self.cfg.harness.id() {
            observed_models = self.reg.lightweight_model_hints(&root)?;
        }
        for model in [default_model.as_ref(), self.cfg.defaults.model.as_ref()]
            .into_iter()
            .flatten()
        {
            if valid_project_model(model) && !observed_models.contains(model) {
                observed_models.push(model.clone());
            }
        }
        let thinking_levels = self
            .cfg
            .harness
            .launch_thinking_levels()
            .iter()
            .map(|level| (*level).to_owned())
            .collect();
        Ok(ProjectLaunchOptions {
            default_model,
            default_thinking,
            observed_models,
            thinking_levels,
        })
    }

    pub(crate) async fn create_lightweight_project(
        self: &Arc<Self>,
        p: ProjectCreateParams,
    ) -> std::result::Result<ProjectCreated, TxError> {
        let (created, inserted) = {
            // Recreate must not stop the old director while a new owner-held
            // branch is being born under it.
            let _root = self.director_lock.lock().await;
            // Confirm the exact historical operation, even if today's
            // profile or state root would refuse a new project.
            if let Some(receipt) = self.reg.replayed_lightweight_create(&p)? {
                return Ok(receipt);
            }
            self.require_open().map_err(TxError::Refused)?;
            self.validate_lightweight_opening(&p.text)
                .map_err(TxError::Refused)?;
            if p.model.is_some() || p.thinking.is_some() {
                self.cfg
                    .harness
                    .validate_project_launch_options()
                    .map_err(TxError::Refused)?;
            }
            if p.model
                .as_deref()
                .is_some_and(|model| !valid_project_model(model))
            {
                return Err(
                    "project model must be an exact provider/model ID of at most 256 bytes".into(),
                );
            }
            if let Some(thinking) = &p.thinking {
                self.cfg.harness.validate_thinking(thinking).map_err(|_| {
                    TxError::Refused("unsupported project launch thinking level".into())
                })?;
            }
            let repository = match &p.repository {
                Some(requested) => Some(
                    self.verify_project_repository(requested)
                        .await
                        .map_err(TxError::Refused)?,
                ),
                None => None,
            };
            // No async work under admission. Recheck daemon state after the
            // read-only JJ queries before persisting any launch intent.
            let _gate = self.admission.lock().unwrap();
            self.require_open().map_err(TxError::Refused)?;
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
                mcp: Some(self.cfg.defaults.mcp.clone().unwrap_or(McpSel::Inherit)),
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
                repository.as_ref(),
            )?
        };
        if inserted {
            self.publish_row(&created.lead_id);
            self.drain_queue();
        }
        Ok(created)
    }

    async fn verify_project_repository(&self, requested: &str) -> Result<ProjectRepository> {
        let requested = Path::new(requested);
        if !requested.is_absolute() {
            return Err("project repository must be an absolute JJ checkout path".into());
        }
        let canonical = requested
            .canonicalize()
            .map_err(ctx("project repository path"))?;
        self.reject_workspace_symlink_escape(
            &crate::util::lexical_normalize(requested),
            &canonical,
        )?;
        self.require_external_project_source(&canonical)?;
        let source = canonical
            .to_str()
            .filter(|p| !p.chars().any(char::is_control))
            .ok_or("project repository must have a UTF-8 path without control characters")?
            .to_owned();
        let store = self
            .exact_project_store(&canonical)
            .await?
            .ok_or("project repository must be the exact root of a registered JJ checkout")?;
        self.require_external_project_source(Path::new(&store.root))?;
        Ok(ProjectRepository { source, store })
    }

    fn require_external_project_source(&self, source: &Path) -> Result<()> {
        let managed = crate::util::canonicalize_or_keep(&self.cfg.paths.workspaces());
        if source.starts_with(managed) {
            return Err("the project repository checkout and its JJ store owner must be outside Demi-managed workspaces".into());
        }
        self.reject_cwd_only_membership(source)
    }

    async fn exact_project_store(&self, source: &Path) -> Result<Option<BoardStore>> {
        let (jj, source) = (self.cfg.jj.clone(), source.to_owned());
        tokio::task::spawn_blocking(move || jj.exact_board_store(&source))
            .await
            .map_err(ctx("verify project repository task"))
    }

    /// Use existing tree authority to find the lightweight lead; workspace
    /// lineage still belongs to the implementation worker and its subtree.
    pub(crate) fn bound_project(
        &self,
        member: &AgentId,
    ) -> Result<Option<(AgentId, ProjectRepository)>> {
        let Some(authority) = self.reg.authority(member)? else {
            return Ok(None);
        };
        Ok(self
            .reg
            .project_repository(&authority.lead_id)?
            .map(|repo| (authority.lead_id, repo)))
    }

    /// Recheck under the same repo gate as the pin or workspace add. Direct
    /// workers must use the exact bound external checkout; deeper workers
    /// may use their own managed sources in that same verified store.
    pub(crate) async fn require_bound_creation_source(
        &self,
        lead: &AgentId,
        repository: &ProjectRepository,
        parent: Option<&AgentId>,
        source: &Path,
        owner: &Path,
    ) -> Result<()> {
        let source = if parent == Some(lead) {
            if source != Path::new(&repository.source) {
                return Err(
                    "request_workspace must use this project's exact bound repository checkout"
                        .into(),
                );
            }
            self.require_external_project_source(source)?;
            self.require_external_project_source(owner)?;
            source.to_owned()
        } else {
            source
                .canonicalize()
                .map_err(ctx("project workspace source"))?
        };
        if owner != Path::new(&repository.store.root)
            || self.exact_project_store(&source).await?.as_ref() != Some(&repository.store)
        {
            return Err("the bound project repository no longer matches the implementation source; no substitute checkout is allowed".into());
        }
        Ok(())
    }

    pub(super) fn require_bound_store(
        &self,
        repository: &ProjectRepository,
        workspace: &WorkspaceRecord,
    ) -> Result<()> {
        if !workspace.owned
            || BoardStore::at_owner(&workspace.repo_root).as_ref() != Some(&repository.store)
        {
            return Err("managed implementation workspace must belong to the bound project's verified repository store".into());
        }
        Ok(())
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
