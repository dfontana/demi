//! A project MCP selection is draft metadata, not the director's live state.
use super::*;
use demi_protocol::project::{ProjectMcpCatalog, ProjectMcpCatalogParams};

#[derive(Clone)]
pub(super) struct Choice {
    pub(super) selection: ProjectMcpSelection,
    // The last reviewed count of usable definitions for this source.
    // Presentation only: Start receives identities, not counts.
    offered: usize,
    repository: Option<String>,
    changed: bool,
}

impl Choice {
    fn same_repository(&self, repository: Option<&str>) -> bool {
        self.repository.as_deref().map(Path::new) == repository.map(Path::new)
    }

    fn needs_review(&self, repository: Option<&str>) -> bool {
        self.changed || !self.same_repository(repository)
    }
}

impl Draft {
    pub(super) fn mark_mcp_refusal(&mut self, error: &OperationError) {
        // A known pre-creation refusal invalidates the choices, not the
        // draft. An uncertain result still follows the receipt-check path.
        if let OperationError::Refused(reason) = error
            && (reason.starts_with("MCP choices changed or are invalid")
                || reason.starts_with("Check repo .mcp.json:")
                || reason.starts_with("Check global mcp.json:"))
            && let Some(mcp) = &mut self.mcp
        {
            mcp.changed = true;
        }
    }
}

impl App {
    pub(in crate::app) fn set_project_mcp_available(&mut self, available: bool) {
        self.dirty |= self.desk.lightweight.mcp_supported != available;
        self.desk.lightweight.mcp_supported = available;
    }

    pub(super) fn project_mcp_block(&self, draft: &Draft) -> Option<&'static str> {
        let mcp = draft.mcp.as_ref()?;
        if !self.desk.lightweight.mcp_supported {
            Some("MCP unavailable · draft kept")
        } else if mcp.needs_review(draft.repository.as_deref()) {
            Some("MCP changed · review with /mcp")
        } else {
            None
        }
    }

    pub(in crate::app) fn project_mcp_footer(&self) -> Option<(String, bool)> {
        let draft = self
            .desk
            .lightweight
            .drafts
            .get(self.project_prompt_root()?)?;
        let clickable =
            self.input_owner() == InputOwner::Desk && self.project_mcp_controls_available();
        let status = match &draft.mcp {
            None if clickable || self.project_mcp_panel_active() => self
                .project_mcp_default_counts()
                .map_or_else(|| "default".into(), |(n, total)| format!("{n}/{total}")),
            None => return None,
            Some(mcp) if mcp.needs_review(draft.repository.as_deref()) => "review".into(),
            Some(mcp) => format!("{}/{}", mcp.selection.servers.len(), mcp.offered),
        };
        Some((format!("mcp {status}"), clickable))
    }

    pub(in crate::app) fn project_mcp_context(&self) -> Option<(ProjectMcpCatalogParams, u64)> {
        let root = self.project_prompt_root()?;
        let draft = self.desk.lightweight.drafts.get(root)?;
        (draft.attempt.is_none() && draft.repository_field.is_none()).then(|| {
            (
                ProjectMcpCatalogParams {
                    director_id: root.clone(),
                    repository: draft.repository.clone(),
                },
                self.desk.lightweight.visit,
            )
        })
    }

    pub(in crate::app) fn project_mcp_can_read(&self, params: &ProjectMcpCatalogParams) -> bool {
        self.desk.lightweight.mcp_supported
            && self.project_start_online(&params.director_id)
            && self.command_worker_open()
    }

    pub(in crate::app) fn project_mcp_controls_available(&self) -> bool {
        self.project_mcp_context().is_some_and(|(params, _)| {
            self.project_mcp_can_read(&params)
                || self.desk.lightweight.drafts[&params.director_id]
                    .mcp
                    .is_some()
        })
    }

    pub(in crate::app) fn project_mcp_choice(
        &self,
        params: &ProjectMcpCatalogParams,
    ) -> Option<(&ProjectMcpSelection, bool)> {
        let mcp = self
            .desk
            .lightweight
            .drafts
            .get(&params.director_id)?
            .mcp
            .as_ref()?;
        Some((
            &mcp.selection,
            mcp.needs_review(params.repository.as_deref()),
        ))
    }

    pub(in crate::app) fn review_project_mcp(
        &mut self,
        params: &ProjectMcpCatalogParams,
        catalog: &ProjectMcpCatalog,
        offered: usize,
    ) {
        if let Some(draft) = self.desk.lightweight.drafts.get_mut(&params.director_id)
            && let Some(mcp) = &mut draft.mcp
            && mcp.same_repository(params.repository.as_deref())
        {
            mcp.changed |= mcp.selection.global_sha256 != catalog.global_sha256
                || !mcp
                    .selection
                    .servers
                    .iter()
                    .all(|entry| catalog.servers.contains(entry));
            if !mcp.changed {
                mcp.offered = offered;
            }
        }
    }

    pub(in crate::app) fn project_mcp_read_failed(&mut self, params: &ProjectMcpCatalogParams) {
        if let Some(mcp) = self
            .desk
            .lightweight
            .drafts
            .get_mut(&params.director_id)
            .and_then(|draft| draft.mcp.as_mut())
            && mcp.same_repository(params.repository.as_deref())
        {
            mcp.changed = true;
        }
    }

    pub(in crate::app) fn save_project_mcp(
        &mut self,
        params: &ProjectMcpCatalogParams,
        selection: Option<(ProjectMcpSelection, usize)>,
    ) {
        let draft = self
            .desk
            .lightweight
            .drafts
            .get_mut(&params.director_id)
            .expect("verified project draft");
        draft.mcp = selection.map(|(selection, offered)| Choice {
            selection,
            offered,
            repository: params.repository.clone(),
            changed: false,
        });
        draft.revision += 1;
        draft.error = None;
        draft.feedback = None;
        self.invalidate_desk_paint();
    }

    pub(in crate::app::desk) fn activate_project_mcp_control(&mut self, root: AgentId, visit: u64) {
        if self.drain_feed()
            && self.input_owner() == InputOwner::Desk
            && self
                .project_mcp_context()
                .is_some_and(|(params, current)| params.director_id == root && current == visit)
        {
            self.open_project_mcp(false);
        }
    }

    pub(in crate::app::desk) fn run_project_mcp_slash(&mut self, text: &str, arguments: &str) {
        if !arguments.is_empty() || text.lines().count() > 1 {
            self.project_draft_feedback(Severity::Warning, "/mcp takes no arguments · draft kept");
        } else if !self.project_mcp_controls_available() {
            self.project_draft_feedback(Severity::Warning, "Project MCP unavailable · draft kept");
        } else {
            self.open_project_mcp(true);
        }
    }
}
