//! Owner-only creation of a workspace-free project lead. It enters the
//! ordinary admission FIFO with its own writer and no workspace placement.
use super::*;
use crate::attachments::{Hub, ProjectOpeningFiles};
use crate::registry::TxError;
use crate::workspace::{BoardStore, ProjectRepository};
use demi_protocol::agent::{McpSel, SpawnSpec};
use demi_protocol::daemon::SendMode;
use demi_protocol::project::{
    ProjectCreateParams, ProjectCreated, ProjectLaunchOptions, ProjectMcpCatalog,
    ProjectMcpCatalogParams, valid_project_model,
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

    pub(crate) async fn project_mcp_catalog(
        &self,
        params: ProjectMcpCatalogParams,
    ) -> Result<ProjectMcpCatalog> {
        self.cfg.harness.validate_project_mcp()?;
        let root = self
            .reg
            .agent(&params.director_id)?
            .filter(|a| a.is_root_director() && a.depth == 0)
            .ok_or("the selected director is no longer available; reopen the project draft")?;
        let repository = match params.repository {
            Some(requested) => Some(self.verify_project_repository(&requested).await?),
            None => None,
        };
        let inventory = crate::mcp::project_inventory(&self.cfg.pi_agent_dir, repository.as_ref())?;
        Ok(ProjectMcpCatalog {
            default: root
                .spec
                .mcp
                .or_else(|| self.cfg.defaults.mcp.clone())
                .unwrap_or(McpSel::Inherit),
            servers: inventory.servers,
            global_sha256: inventory.global_sha256,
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
            self.validate_lightweight_opening(&p.text, p.files.is_some())
                .map_err(TxError::Refused)?;
            if let Some(files) = &p.files
                && (files.draft.id != p.director_id || files.draft.authority.is_some())
            {
                return Err("Files belong to another project draft".into());
            }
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
            if let Some(selection) = &p.mcp {
                self.cfg
                    .harness
                    .validate_project_mcp()
                    .map_err(TxError::Refused)?;
                // Validate the merged catalogue even for a global choice: a
                // new local definition must not silently shadow the draft.
                crate::mcp::check_project_selection(
                    &self.cfg.pi_agent_dir,
                    repository.as_ref(),
                    selection,
                )
                .map_err(TxError::Refused)?;
            }
            // No async work under admission. Recheck daemon state after the
            // read-only JJ queries before persisting any launch intent.
            let _gate = self.admission.lock().unwrap();
            self.require_open().map_err(TxError::Refused)?;
            self.check_planning_parent().map_err(TxError::Refused)?;
            // File-bearing submissions use the private cache slot reserved for
            // this draft. The same transaction publishes both the lead and
            // its opening; a refused insert never gives a writer the slot.
            match &p.files {
                Some(files) => Hub::create_project(self, files, |opening| {
                    self.insert_new_project(&p, repository.as_ref(), Some(opening))
                })?,
                None => self.insert_new_project(&p, repository.as_ref(), None)?,
            }
        };
        if inserted {
            self.publish_row(&created.lead_id);
            self.drain_queue();
        }
        Ok(created)
    }

    fn insert_new_project(
        &self,
        p: &ProjectCreateParams,
        repository: Option<&ProjectRepository>,
        files: Option<ProjectOpeningFiles>,
    ) -> std::result::Result<(ProjectCreated, bool), TxError> {
        let id = files
            .as_ref()
            .map_or_else(|| AgentId(ulid()), |f| f.lead_id.clone());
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
            tools: self
                .cfg
                .defaults
                .tools
                .as_ref()
                .map(|tools| tools.join(",")),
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
                files: files.map(Box::new),
                mode: SendMode::Auto,
                origin: Origin::Human,
            }),
            followups: Vec::new(),
        };
        self.reg.insert_scoped_lightweight_project(
            p,
            &mut rec,
            &intent,
            self.cfg.limits.current().max_depth,
            repository,
            &self.cfg.pi_agent_dir.join("mcp.json"),
        )
    }

    pub(crate) async fn verify_project_repository(
        &self,
        requested: &str,
    ) -> Result<ProjectRepository> {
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
        if self.is_agent_state_cwd(source) {
            return Err("private agent state is not a project repository source".into());
        }
        self.reject_cwd_only_membership(source)
    }

    async fn exact_project_store(&self, source: &Path) -> Result<Option<BoardStore>> {
        let (jj, source) = (self.cfg.jj.clone(), source.to_owned());
        tokio::task::spawn_blocking(move || jj.exact_board_store(&source))
            .await
            .map_err(ctx("verify project repository task"))
    }

    /// Find the explicit source binding through the live project edge. It
    /// does not change workspace lineage or authorize a join.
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

    /// Recheck under the same repo gate as the pin or workspace add. Use
    /// the exact external checkout unless the actual source is the caller's
    /// active managed workspace. The caller separately admits that source.
    pub(crate) async fn require_bound_creation_source(
        &self,
        repository: &ProjectRepository,
        parent: Option<&AgentId>,
        source: &Path,
        owner: &Path,
    ) -> Result<()> {
        let parent_workspace = parent
            .map(|id| self.reg.agent(id))
            .transpose()?
            .flatten()
            .and_then(|parent| parent.workspace_id)
            .map(|id| self.reg.workspace(&id))
            .transpose()?
            .flatten();
        let canonical_source = if let Some(workspace) =
            parent_workspace.filter(|w| w.path == source && w.state.is_active())
        {
            self.require_bound_store(repository, &workspace)?;
            source
                .canonicalize()
                .map_err(ctx("project workspace source"))?
        } else {
            if source != Path::new(&repository.source) {
                return Err(
                    "dispatch must use the project's exact bound repository checkout".into(),
                );
            }
            self.require_external_project_source(source)?;
            self.require_external_project_source(owner)?;
            source.to_owned()
        };
        if owner != Path::new(&repository.store.root)
            || self.exact_project_store(&canonical_source).await?.as_ref()
                != Some(&repository.store)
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

    fn validate_lightweight_opening(&self, text: &str, has_files: bool) -> Result<()> {
        if !self.cfg.harness.supports_lightweight() {
            return Err("the configured harness cannot start a workspace-free project".into());
        }
        let trimmed = text.trim();
        if (trimmed.is_empty() && !has_files)
            || text.len() > demi_protocol::project::MAX_PROJECT_TEXT_BYTES
        {
            return Err("start a project with a nonblank prompt of at most 64 KiB".into());
        }
        // There is no addressed writer or verified command catalogue before
        // creation. Match the local draft rule, keeping absolute paths such
        // as /tmp/fixture available as ordinary input.
        let slash_command = trimmed.strip_prefix('/').is_some_and(|body| {
            let end = body.find(char::is_whitespace).unwrap_or(body.len());
            let name = &body[..end];
            !demi_protocol::project::project_path_token(name)
        });
        if trimmed.starts_with('!') || slash_command {
            return Err("start a project with a prompt, not a command".into());
        }
        Ok(())
    }

    pub(crate) fn is_agent_state_cwd(&self, canonical: &Path) -> bool {
        canonical.starts_with(crate::util::canonicalize_or_keep(
            &self.cfg.paths.state.join("agents"),
        ))
    }

    pub(super) fn check_shared_state_cwd(&self, canonical: &Path) -> Result<()> {
        if self.is_agent_state_cwd(canonical) {
            check_outside_repository(canonical)?;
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

    /// The workspace-free cwd is a private application directory, not a
    /// checkout. Never fall back to the director's cwd, HOME, or a repository.
    pub(crate) fn prepare_planning_cwd(&self, rec: &AgentRecord) -> Result<()> {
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
                    return Err("private agent state directory is inside a repository".into());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("verify planning directory: {e}")),
            }
        }
    }
    Ok(())
}
