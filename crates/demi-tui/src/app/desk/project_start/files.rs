//! Opening files belong to one local project draft, never to a chat under
//! the same director. The creating director is a scope, not a writer.
use super::*;
use crate::app::attachments::append_refs;
use crate::app::imports::ImportTarget;
use demi_protocol::attachment::{AttachmentDraft, AttachmentRef, MAX_FILES, ProjectAttachments};

pub(super) struct Files {
    pub(super) draft: AttachmentDraft,
    pub(super) refs: Vec<AttachmentRef>,
    valid: bool,
}

impl Draft {
    pub(super) fn file_count(&self) -> usize {
        self.files.as_ref().map_or(0, |files| files.refs.len())
    }

    pub(super) fn opening_files(&self) -> Option<ProjectAttachments> {
        let files = self.files.as_ref().filter(|files| !files.refs.is_empty())?;
        Some(ProjectAttachments {
            draft: files.draft.clone(),
            attachments: files.refs.iter().map(|file| file.id.clone()).collect(),
        })
    }

    fn slots_mut(&mut self) -> impl Iterator<Item = &mut Files> {
        self.files
            .iter_mut()
            .chain(self.stash.iter_mut().flat_map(|s| &mut s.files))
    }
}

impl App {
    pub(in crate::app) fn set_project_files_available(&mut self, available: bool) {
        self.dirty |= self.desk.lightweight.files_supported != available;
        self.desk.lightweight.files_supported = available;
    }

    pub(in crate::app) fn project_file_drafts(&self) -> Vec<AttachmentDraft> {
        self.desk
            .lightweight
            .drafts
            .values()
            .flat_map(|draft| {
                draft
                    .files
                    .iter()
                    .chain(draft.stash.iter().flat_map(|s| &s.files))
            })
            .filter(|files| files.valid && !files.refs.is_empty())
            .map(|files| files.draft.clone())
            .collect()
    }

    // Keep expired chips until explicitly removed. Never degrade Start to
    // text-only, or unlock an operation whose receipt is still unknown.
    pub(in crate::app) fn expire_project_files(&mut self, target: &AttachmentDraft) {
        if let Some(draft) = self.desk.lightweight.drafts.get_mut(&target.id) {
            for files in draft.slots_mut().filter(|files| &files.draft == target) {
                files.valid = false;
                self.dirty = true;
            }
        }
    }

    pub(in crate::app) fn invalidate_project_files(&mut self, generation: Option<&str>) {
        for files in self
            .desk
            .lightweight
            .drafts
            .values_mut()
            .flat_map(Draft::slots_mut)
        {
            files.valid &= Some(files.draft.cache_generation.as_str()) == generation;
        }
    }

    pub(in crate::app) fn project_has_files(&self) -> bool {
        self.project_prompt_root()
            .and_then(|id| self.desk.lightweight.drafts.get(id))
            .is_some_and(|draft| draft.file_count() > 0)
    }

    pub(in crate::app) fn painted_project_input(&self) -> Option<(AgentId, u64, u64)> {
        let (root, visit, revision) = self.hit_rects.project_input.as_ref()?;
        let (editor, current_revision) = self.project_draft_editor()?;
        (self.input_owner() == InputOwner::Desk
            && self.action.is_none()
            && self.project_prompt_root() == Some(root)
            && self.desk.lightweight.visit == *visit
            && current_revision == *revision
            && !self.project_repository_field_active()
            && editor.is_inserting())
        .then(|| (root.clone(), *visit, *revision))
    }

    fn project_file_scope(&self, root: &AgentId) -> bool {
        self.desk.lightweight.files_supported
            && self.link.feed.is_some()
            && self.project_start_online(root)
            && self.agent_telemetry(root).is_some_and(|row| {
                row.role == Role::Director
                    && row.depth == 0
                    && row.parent_id.is_none()
                    && row.project_authority.is_none()
            })
    }

    pub(super) fn project_file_block(&self, root: &AgentId, draft: &Draft) -> Option<&'static str> {
        let files = draft
            .files
            .as_ref()
            .filter(|files| !files.refs.is_empty())?;
        if !files.valid
            || self.attachments.generation.as_ref() != Some(&files.draft.cache_generation)
        {
            Some("Files expired · Alt+d remove")
        } else if &files.draft.id != root || !self.project_file_scope(root) {
            Some("Project files unavailable · draft kept")
        } else {
            None
        }
    }

    // A gap can end and resume inside a single drain. Retire staging, not
    // committed refs, even if the same director and cache return immediately.
    pub(in crate::app) fn observe_project_file_context(&mut self) {
        if let Some(root) = self.project_prompt_root().cloned()
            && !self.project_file_scope(&root)
            && let Some(draft) = self.desk.lightweight.drafts.get_mut(&root)
        {
            draft.file_attempt = draft.file_attempt.wrapping_add(1);
        }
    }

    fn project_import_context(&self) -> Option<(AgentId, u64)> {
        let (root, visit, _) = self.painted_project_input()?;
        let draft = self.desk.lightweight.drafts.get(&root)?;
        (!self.mutation_pending()
            && self.desk_root().as_ref() == Some(&root)
            && self.project_file_scope(&root)
            && draft.file_count() < MAX_FILES
            && self.project_file_block(&root, draft).is_none())
        .then_some((root, visit))
    }

    pub(in crate::app) fn project_import_target(&mut self) -> Option<ImportTarget> {
        let (root, visit) = self.project_import_context()?;
        let generation = self.attachments.generation.as_ref()?;
        let draft = self.desk.lightweight.drafts.get_mut(&root)?;
        if draft.files.as_ref().is_none_or(|files| !files.valid) {
            draft.files = Some(Files {
                draft: AttachmentDraft {
                    id: root,
                    draft_id: crate::operation_id::new_id().ok()?,
                    authority: None,
                    cache_generation: generation.clone(),
                },
                valid: true,
                refs: Vec::new(),
            });
        }
        Some(ImportTarget::Project {
            draft: draft.files.as_ref()?.draft.clone(),
            visit,
            attempt: draft.file_attempt,
        })
    }

    pub(in crate::app) fn project_import_count(&self, target: &ImportTarget) -> Option<usize> {
        let ImportTarget::Project {
            draft,
            visit,
            attempt,
        } = target
        else {
            return None;
        };
        let (root, current_visit) = self.project_import_context()?;
        let current = self.desk.lightweight.drafts.get(&root)?;
        let files = current.files.as_ref()?;
        (*visit == current_visit
            && *attempt == current.file_attempt
            && files.valid
            && draft == &files.draft)
            .then_some(files.refs.len())
    }

    pub(in crate::app) fn append_project_refs(
        &mut self,
        target: &ImportTarget,
        refs: Vec<AttachmentRef>,
    ) -> bool {
        if self.project_import_count(target).is_none() {
            return false;
        }
        let ImportTarget::Project { draft, .. } = target else {
            return false;
        };
        let draft = self
            .desk
            .lightweight
            .drafts
            .get_mut(&draft.id)
            .expect("checked project");
        if !append_refs(&mut draft.files.as_mut().expect("checked draft").refs, refs) {
            return false;
        }
        draft.revision += 1;
        draft.feedback = None;
        self.reset_popup_choice();
        self.dirty = true;
        true
    }

    pub(super) fn remove_project_file(&mut self) {
        let Some(scope) = self.project_prompt_stash_scope() else {
            return;
        };
        if !self.drain_feed()
            || self.input_owner() != InputOwner::Desk
            || self.project_repository_field_active()
            || self.project_prompt_stash_scope().as_ref() != Some(&scope)
        {
            return;
        }
        let draft = self
            .desk
            .lightweight
            .drafts
            .get_mut(&scope.0)
            .expect("checked draft");
        let Some(files) = &mut draft.files else {
            return;
        };
        if files.refs.pop().is_none() {
            return;
        }
        if files.refs.is_empty() {
            self.imports.forget_project_preview(&files.draft);
            draft.files = None;
        }
        draft.revision += 1;
        draft.feedback = None;
        self.reset_popup_choice();
        self.notice(Severity::Info, "Attachment removed from draft");
    }
}
