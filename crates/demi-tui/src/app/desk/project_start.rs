//! Owner-only lightweight project composer. A local draft is not an agent
//! and a creation receipt proves neither prompt delivery nor live authority.
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use crossterm::event::KeyModifiers;
use demi_protocol::project::{
    ProjectCreateParams, ProjectCreateStatusParams, ProjectCreated, ProjectMcpSelection,
    ProjectRenameParams, ProjectRenamed,
};

use super::*;
use crate::app::{InputOwner, PickerKind};

mod files;
mod launch;
mod mcp;

use crate::app::host::{DeskRead, DeskReadResult};
use crate::editor::{self, Editor, Outcome, StashedPrompt, SubmitKind};
pub(in crate::app) use launch::project_draft_slash;

// Local recovery only: never persist this private text or grow a second log.
const FIRST_PROMPT_COPIES: usize = 32;
const REPOSITORY_PATH_LINE_ERROR: &str = "path must be a single line without control characters";

#[derive(Default)]
pub(super) struct Projects {
    supported: bool,
    repository_supported: bool,
    files_supported: bool,
    visit: u64,
    drafts: HashMap<AgentId, Draft>,
    first_prompts: VecDeque<FirstPromptCopy>,
    rename: Editor,
    renaming: Option<(ProjectRenameParams, u64)>,
    status_due: Option<ProjectCreateStatusParams>,
    launch_options: launch::OptionsRead,
    mcp_supported: bool,
}

#[derive(Default)]
struct Draft {
    editor: Editor,
    revision: u64,
    stash: Option<Stash>,
    files: Option<files::Files>,
    file_attempt: u64,
    launch: LaunchChoice,
    mcp: Option<mcp::Choice>,
    repository: Option<String>,
    repository_field: Option<RepositoryField>,
    attempt: Option<Attempt>,
    error: Option<(&'static str, String)>,
    feedback: Option<(Severity, String)>,
}

struct Stash {
    prompt: StashedPrompt,
    launch: LaunchChoice,
    mcp: Option<mcp::Choice>,
    repository: Option<String>,
    files: Option<files::Files>,
    error: Option<(&'static str, String)>,
}

impl Draft {
    fn select_repository(&mut self, selection: Option<String>) {
        // An inline refusal describes an earlier submission, not this new
        // choice. Keep it when the path did not change (including a trailing
        // `/` from completion); don't discard any receipts or Issues.
        if self.repository.as_deref().map(Path::new) != selection.as_deref().map(Path::new) {
            self.error = None;
        }
        self.repository = selection;
        self.revision += 1;
        self.feedback = None;
    }
}

struct RepositoryField {
    editor: Editor,
    original: Option<String>,
    revision: u64,
    quoted_directory_completed: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct LaunchChoice {
    model: Option<String>,
    thinking: Option<String>,
}

impl LaunchChoice {
    fn inherits(&self) -> bool {
        self.model.is_none() && self.thinking.is_none()
    }
}

struct FirstPromptCopy {
    receipt: ProjectCreated,
    file_count: usize,
    text: String,
    launch: LaunchChoice,
    repository: Option<String>,
}

enum Attempt {
    Waiting(ProjectCreateStatusParams, u64),
    Held(ProjectCreateStatusParams, Option<u64>),
    Created(ProjectCreated, Option<u64>),
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct PromptAction {
    root: AgentId,
    visit: u64,
    intent: Intent,
}

#[derive(Clone, PartialEq, Eq)]
enum Intent {
    Send(
        String,
        LaunchChoice,
        Option<String>,
        Option<Box<demi_protocol::attachment::ProjectAttachments>>,
        Option<Box<ProjectMcpSelection>>,
        u64,
    ),
    Check(String),
    Open(AgentId, String),
    Rename(AgentId, u64, String),
}

impl App {
    pub(in crate::app) fn set_lightweight_projects_available(&mut self, available: bool) {
        self.desk.lightweight.supported = available;
    }

    pub(in crate::app) fn set_project_repository_available(&mut self, available: bool) {
        // Losing capability must never discard an already selected source.
        self.desk.lightweight.repository_supported = available;
    }

    pub(in crate::app) fn project_repository_available(&self) -> bool {
        self.desk.lightweight.repository_supported
    }

    pub(in crate::app) fn project_repository_controls_available(&self) -> bool {
        if self.desk.page() != Some(&Page::NewProject) {
            return false;
        }
        self.project_prompt_root()
            .and_then(|root| self.desk.lightweight.drafts.get(root))
            .is_some_and(|draft| {
                draft.attempt.is_none()
                    && (self.project_repository_available() || draft.repository.is_some())
            })
    }

    pub(super) fn lightweight_project_available(&self) -> bool {
        self.desk.lightweight.supported
            || self
                .desk
                .root
                .as_ref()
                .is_some_and(|id| self.desk.lightweight.drafts.contains_key(id))
    }

    pub(in crate::app) fn can_start_project_from_general(&self) -> bool {
        !self.desk_is_open()
            && self.active_topic().is_none()
            && matches!(self.focus, Focus::Transcript | Focus::Input)
            && self.selected.as_ref().is_some_and(|id| {
                self.desk_root().as_ref() == Some(id)
                    && (self.desk.lightweight.supported
                        || self.desk.lightweight.drafts.contains_key(id))
            })
    }

    fn project_start_online(&self, root: &AgentId) -> bool {
        self.desk.lightweight.supported
            && self.link.state == super::super::Link::Up
            && self.session_snapshot_ready().is_ok()
            && self.director_root_for(root).as_ref() == Some(root)
    }

    pub(in crate::app) fn open_project_prompt(&mut self) {
        let top_desk = self.desk_is_open() && self.desk.page() == Some(&Page::Projects);
        if !(top_desk && self.lightweight_project_available()
            || self.can_start_project_from_general())
        {
            return;
        }
        let Some(root) = self.desk_root() else {
            return;
        };
        self.desk_open(Page::NewProject, None, top_desk);
        if self.project_prompt_root() == Some(&root) {
            self.dismiss_pickers();
            self.reset_project_completion();
            let draft = self.desk.lightweight.drafts.entry(root).or_default();
            if draft.attempt.is_none() {
                enter_insert(&mut draft.editor);
            }
        }
    }

    pub(in crate::app) fn project_prompt_root(&self) -> Option<&AgentId> {
        (self.desk_is_open() && self.desk.page() == Some(&Page::NewProject))
            .then_some(self.desk.root.as_ref())
            .flatten()
    }

    pub(in crate::app) fn project_draft_editor(&self) -> Option<(&Editor, u64)> {
        let draft = self
            .desk
            .lightweight
            .drafts
            .get(self.project_prompt_root()?)?;
        draft
            .attempt
            .is_none()
            .then_some((&draft.editor, draft.revision))
    }

    #[cfg(test)]
    pub(in crate::app) fn project_draft_repository(&self) -> Option<&str> {
        self.desk
            .lightweight
            .drafts
            .get(self.project_prompt_root()?)?
            .repository
            .as_deref()
    }

    pub(in crate::app) fn project_repository_field_editor(&self) -> Option<(&Editor, u64)> {
        let draft = self
            .desk
            .lightweight
            .drafts
            .get(self.project_prompt_root()?)?;
        let field = draft.repository_field.as_ref()?;
        draft
            .attempt
            .is_none()
            .then_some((&field.editor, field.revision))
    }

    pub(in crate::app) fn project_repository_field_active(&self) -> bool {
        self.project_repository_field_editor().is_some()
    }

    pub(in crate::app) fn project_repository_field_edit(
        &mut self,
        quoted_directory_completed: bool,
        edit: impl FnOnce(&mut Editor),
    ) {
        let Some(root) = self.project_prompt_root().cloned() else {
            return;
        };
        if let Some(field) = self
            .desk
            .lightweight
            .drafts
            .get_mut(&root)
            .filter(|draft| draft.attempt.is_none())
            .and_then(|draft| draft.repository_field.as_mut())
        {
            edit(&mut field.editor);
            field.revision += 1;
            field.quoted_directory_completed = quoted_directory_completed;
            self.reset_popup_choice();
            self.dirty = true;
        }
    }

    pub(in crate::app) fn project_draft_edit(&mut self, edit: impl FnOnce(&mut Editor)) {
        let Some(root) = self.project_prompt_root().cloned() else {
            return;
        };
        if let Some(draft) = self.desk.lightweight.drafts.get_mut(&root)
            && draft.attempt.is_none()
        {
            edit(&mut draft.editor);
            draft.revision += 1;
            draft.feedback = None;
            self.reset_popup_choice();
            self.dirty = true;
        }
    }

    pub(in crate::app) fn project_local_feedback(&mut self, severity: Severity, text: String) {
        if let Some(root) = self.project_prompt_root().cloned()
            && let Some(draft) = self.desk.lightweight.drafts.get_mut(&root)
            && draft.attempt.is_none()
        {
            draft.feedback = Some((severity, text));
            self.dirty = true;
        }
    }

    fn project_draft_feedback(&mut self, severity: Severity, text: impl Into<String>) {
        let text = text.into();
        self.project_local_feedback(severity, text.clone());
        self.notice(severity, text);
    }

    fn reset_project_completion(&mut self) {
        self.reset_popup_choice();
        self.popup.at_dismissed = None;
        self.popup.path_tab_wait = None;
        self.popup.listings.clear();
        self.popup.at_ranked = None;
    }

    pub(in crate::app) fn project_prompt_page(&self) -> bool {
        self.desk_is_open()
            && matches!(
                self.desk.page(),
                Some(Page::NewProject | Page::RenameProject(..))
            )
    }

    pub(super) fn leave_project_prompt_page(&mut self) {
        match self.desk.page() {
            Some(Page::NewProject) => {
                if self.project_mcp_panel_active() {
                    self.dismiss_panel();
                }
                self.reset_project_completion();
                self.dismiss_pickers();
                self.desk.lightweight.launch_options.clear();
                if let Some(root) = &self.desk.root
                    && let Some(draft) = self.desk.lightweight.drafts.get_mut(root)
                {
                    draft.feedback = None;
                    if let Some(Attempt::Created(_, auto_visit)) = draft.attempt.as_mut() {
                        *auto_visit = None;
                    }
                    if draft.attempt.is_none()
                        && draft.stash.is_none()
                        && draft.file_count() == 0
                        && draft.editor.text().is_empty()
                        && draft.launch.inherits()
                        && draft.mcp.is_none()
                        && draft.repository.is_none()
                        && draft.repository_field.is_none()
                    {
                        self.desk.lightweight.drafts.remove(root);
                    }
                }
            }
            Some(Page::RenameProject(..)) => self.desk.lightweight.rename = Editor::default(),
            _ => return,
        }
        self.desk.lightweight.visit += 1;
    }

    pub(super) fn project_prompt_entry_label(&self, root: &AgentId) -> &'static str {
        match self.desk.lightweight.drafts.get(root) {
            Some(Draft {
                attempt: Some(Attempt::Waiting(..)),
                ..
            }) => "n start pending",
            Some(Draft {
                attempt: Some(Attempt::Held(..)),
                ..
            }) => "n check start",
            Some(Draft {
                attempt: Some(Attempt::Created(..)),
                ..
            }) => "n open project",
            Some(draft)
                if !draft.editor.text().is_empty()
                    || draft.stash.is_some()
                    || draft.file_count() > 0
                    || !draft.launch.inherits()
                    || draft.mcp.is_some()
                    || draft.repository.is_some() =>
            {
                "n resume project draft"
            }
            _ => "n new project",
        }
    }

    pub(in crate::app) fn project_prompt_shortcuts(&self) -> bool {
        if matches!(self.desk.page(), Some(Page::RenameProject(..))) {
            return self.desk.lightweight.renaming.is_some()
                || self.desk.lightweight.rename.accepts_global_shortcuts();
        }
        if let Some((editor, _)) = self.project_repository_field_editor() {
            return editor.accepts_global_shortcuts();
        }
        self.project_prompt_root()
            .and_then(|root| self.desk.lightweight.drafts.get(root))
            .is_some_and(|d| d.attempt.is_some() || d.editor.accepts_global_shortcuts())
    }

    pub(in crate::app) fn project_prompt_stash_scope(&self) -> Option<(AgentId, u64)> {
        let root = self.project_prompt_root()?;
        self.desk
            .lightweight
            .drafts
            .get(root)?
            .attempt
            .is_none()
            .then(|| (root.clone(), self.desk.lightweight.visit))
    }

    pub(in crate::app) fn stash_project_prompt(&mut self) {
        let Some((root, _)) = self.project_prompt_stash_scope() else {
            return;
        };
        // Resolve clipboard feedback against the old draft, not its replacement.
        if self.paste_pending() {
            self.cancel_copies("Paste canceled · draft changed");
        }
        let draft = self
            .desk
            .lightweight
            .drafts
            .get_mut(&root)
            .expect("scope has draft");
        if draft.repository_field.is_some() {
            return;
        }
        let (severity, message) = if draft.editor.text().is_empty()
            && draft.file_count() == 0
            && draft.launch.inherits()
            && draft.mcp.is_none()
            && draft.repository.is_none()
        {
            if let Some(stash) = draft.stash.take() {
                draft.editor.restore_prompt(stash.prompt);
                draft.launch = stash.launch;
                draft.mcp = stash.mcp;
                draft.repository = stash.repository;
                draft.files = stash.files;
                draft.error = stash.error;
                draft.file_attempt = draft.file_attempt.wrapping_add(1);
                (Severity::Info, "Project draft restored")
            } else {
                (Severity::Info, "Nothing to stash")
            }
        } else if draft.stash.is_some() {
            (
                Severity::Warning,
                "Both drafts kept · restore into an empty draft with inherited options",
            )
        } else if draft.file_count() > 0 || !draft.editor.text().trim().is_empty() {
            draft.stash = Some(Stash {
                prompt: draft.editor.take_prompt(),
                launch: std::mem::take(&mut draft.launch),
                mcp: draft.mcp.take(),
                repository: draft.repository.take(),
                files: draft.files.take(),
                error: draft.error.take(),
            });
            draft.file_attempt = draft.file_attempt.wrapping_add(1);
            (Severity::Info, "Project draft stashed")
        } else {
            (Severity::Info, "No prompt to stash · project choices kept")
        };
        draft.revision += 1;
        self.reset_project_completion();
        self.project_draft_feedback(severity, message);
    }

    pub(in crate::app) fn cancel_project_prompt_pointer(&mut self) {
        if self.project_prompt_page() {
            self.desk.press = None;
        }
    }

    pub(in crate::app) fn project_prompt_paste(&mut self, text: &str) -> bool {
        self.cancel_project_prompt_pointer();
        if self.project_repository_field_active() {
            self.project_repository_field_edit(false, |editor| editor.paste(text));
        } else if self.project_prompt_root().is_some() {
            self.project_draft_edit(|editor| editor.paste(text));
        } else if self.project_prompt_page() {
            if self.desk.lightweight.renaming.is_none() {
                self.desk.lightweight.rename.paste(
                    &text
                        .chars()
                        .filter(|ch| !ch.is_control())
                        .collect::<String>(),
                );
            }
        } else {
            return false;
        }
        self.dirty = true;
        true
    }

    pub(in crate::app) fn project_prompt_help(
        &self,
    ) -> Option<(&'static str, &'static [(&'static str, &'static str)])> {
        if !self.project_prompt_page() {
            return None;
        }
        if self.project_repository_field_active() {
            return Some((
                "Repository path",
                &[
                    ("Enter", "Choose this root; daemon validates it"),
                    ("@path", "Complete from the TUI launch folder"),
                    ("Ctrl+x", "Clear the saved repository"),
                    ("Esc", "Cancel; previous choice unchanged"),
                ],
            ));
        }
        if let Some(root) = self.project_prompt_root() {
            if self.desk.lightweight.drafts.get(root)?.attempt.is_some() {
                Some((
                    "Project start status",
                    &[
                        ("Enter", "Check status / open exact project"),
                        ("d", "After confirmed creation: done, keep stash"),
                        ("Esc", "Back · keep the check"),
                    ],
                ))
            } else {
                Some((
                    "New project",
                    &[
                        ("Enter", "Send to start this project"),
                        ("/mcp · Space c p", "Choose MCP for this draft"),
                        ("Alt+d", "Remove the last file from this draft"),
                        ("Alt+⇧+s · Alt+Ctrl+s", "Stash / restore"),
                        ("Ctrl+j / Shift+Enter", "Newline · local Helix editing"),
                        ("Ctrl+g", "Open the local $EDITOR"),
                        (
                            "/model · /thinking",
                            "Choose launch preferences, not live settings",
                        ),
                        ("… inherit", "Clear a draft override, even offline"),
                        ("Space c r · /repo", "Choose a source for this new lead"),
                        ("/repo clear", "Clear source · Ctrl+x in picker"),
                        ("@path", "Complete from the TUI launch folder"),
                        ("Esc", "Normal, then back · draft kept"),
                    ],
                ))
            }
        } else {
            Some((
                "Rename project",
                &[
                    ("Enter", "Rename this exact project"),
                    ("Esc", "Normal, then back"),
                ],
            ))
        }
    }

    pub(in crate::app) fn activate_project_repository_control(
        &mut self,
        root: AgentId,
        visit: u64,
    ) {
        if self.drain_feed()
            && self.input_owner() == InputOwner::Desk
            && self.project_prompt_root() == Some(&root)
            && self.desk.lightweight.visit == visit
            && self.project_repository_controls_available()
            && !self.project_repository_field_active()
        {
            self.open_project_repository_field();
        }
    }

    pub(in crate::app) fn open_project_repository_field(&mut self) {
        if self.project_repository_field_active() {
            return;
        }
        let Some(root) = self.project_prompt_root().cloned() else {
            return;
        };
        let repository_supported = self.project_repository_available();
        let Some(draft) = self.desk.lightweight.drafts.get_mut(&root) else {
            return;
        };
        if draft.attempt.is_some() || (!repository_supported && draft.repository.is_none()) {
            self.project_draft_feedback(
                Severity::Warning,
                "Repository binding unavailable · draft kept",
            );
            return;
        }
        let original = draft.repository.clone();
        // Keep the chosen source visible on its own row and start a fresh
        // reference field, so a paste can immediately replace the candidate.
        let mut editor = Editor::default();
        enter_insert(&mut editor);
        draft.repository_field = Some(RepositoryField {
            editor,
            original,
            revision: 0,
            quoted_directory_completed: false,
        });
        self.reset_project_completion();
        self.dirty = true;
    }

    fn cancel_project_repository_field(&mut self) {
        let Some(root) = self.project_prompt_root().cloned() else {
            return;
        };
        if let Some(draft) = self.desk.lightweight.drafts.get_mut(&root) {
            draft.repository_field = None;
        }
        self.reset_project_completion();
        self.dirty = true;
    }

    fn clear_project_repository(&mut self) {
        let Some(root) = self.project_prompt_root().cloned() else {
            return;
        };
        if let Some(draft) = self.desk.lightweight.drafts.get_mut(&root)
            && draft.attempt.is_none()
        {
            draft.select_repository(None);
            draft.repository_field = None;
        }
        self.reset_project_completion();
        self.dirty = true;
    }

    pub(in crate::app) fn set_project_repository_argument(&mut self, argument: &str) {
        let Some(root) = self.project_prompt_root().cloned() else {
            return;
        };
        if !self.project_repository_available() {
            self.project_draft_feedback(
                Severity::Warning,
                "Repository binding unavailable · draft and selection kept",
            );
            return;
        }
        let path = match repository_path(
            argument,
            self.popup.launch_dir.as_deref(),
            self.popup.home.as_deref(),
        ) {
            Ok(path) => path,
            Err(error) => {
                self.project_draft_feedback(
                    Severity::Warning,
                    format!("Repository path unavailable · {error} · draft kept"),
                );
                return;
            }
        };
        if let Some(draft) = self.desk.lightweight.drafts.get_mut(&root)
            && draft.attempt.is_none()
        {
            draft.select_repository(Some(path));
        }
        self.project_draft_edit(|editor| editor.replace(0, editor.text().chars().count(), "", 0));
        self.dirty = true;
    }

    fn project_repository_exact_directory(&self) -> bool {
        let Some((editor, _)) = self.project_repository_field_editor() else {
            return false;
        };
        repository_path(
            &editor.text(),
            self.popup.launch_dir.as_deref(),
            self.popup.home.as_deref(),
        )
        .is_ok_and(|path| path.ends_with('/') && Path::new(&path).is_dir())
    }

    fn commit_project_repository_field(&mut self) {
        let Some(root) = self.project_prompt_root().cloned() else {
            return;
        };
        let Some(field) = self
            .desk
            .lightweight
            .drafts
            .get_mut(&root)
            .and_then(|draft| draft.repository_field.take())
        else {
            return;
        };
        let raw = field.editor.text();
        if raw.trim().is_empty() {
            if let Some(draft) = self.desk.lightweight.drafts.get_mut(&root) {
                draft.repository_field = Some(field);
            }
            return;
        }
        let selection = match repository_path(
            &raw,
            self.popup.launch_dir.as_deref(),
            self.popup.home.as_deref(),
        ) {
            Ok(path) => Some(path),
            Err(error) => {
                if let Some(draft) = self.desk.lightweight.drafts.get_mut(&root) {
                    draft.repository_field = Some(field);
                }
                self.project_draft_feedback(
                    Severity::Warning,
                    format!("Repository path unavailable · {error} · draft kept"),
                );
                return;
            }
        };
        let original = field.original.clone();
        if selection != original && selection.is_some() && !self.project_repository_available() {
            if let Some(draft) = self.desk.lightweight.drafts.get_mut(&root) {
                draft.repository_field = Some(field);
            }
            self.project_draft_feedback(
                Severity::Warning,
                "Repository binding unavailable · selection kept",
            );
            return;
        }
        if let Some(draft) = self.desk.lightweight.drafts.get_mut(&root) {
            draft.select_repository(selection);
        }
        self.reset_project_completion();
        self.dirty = true;
    }

    fn project_prompt_action(&self) -> Option<PromptAction> {
        if self.project_repository_field_active() {
            return None;
        }
        let root = self.desk.root.as_ref()?;
        let intent = match self.desk.page()? {
            Page::NewProject => {
                let draft = self.desk.lightweight.drafts.get(root)?;
                match &draft.attempt {
                    None => Intent::Send(
                        draft.editor.text(),
                        draft.launch.clone(),
                        draft.repository.clone(),
                        draft.opening_files().map(Box::new),
                        draft
                            .mcp
                            .as_ref()
                            .map(|mcp| Box::new(mcp.selection.clone())),
                        draft.revision,
                    ),
                    Some(Attempt::Held(key, None)) => Intent::Check(key.operation_id.clone()),
                    Some(Attempt::Created(created, _)) => {
                        Intent::Open(created.lead_id.clone(), created.operation_id.clone())
                    }
                    _ => return None,
                }
            }
            Page::RenameProject(lead, rev) if self.desk.lightweight.renaming.is_none() => {
                Intent::Rename(lead.clone(), *rev, self.desk.lightweight.rename.text())
            }
            _ => return None,
        };
        Some(PromptAction {
            root: root.clone(),
            visit: self.desk.lightweight.visit,
            intent,
        })
    }

    pub(super) fn activate_project_prompt_action(&mut self, action: PromptAction) {
        if !self.drain_feed()
            || self.input_owner() != InputOwner::Desk
            || self.project_prompt_action().as_ref() != Some(&action)
        {
            self.notice(
                Severity::Warning,
                "Project context changed · no action taken",
            );
            return;
        }
        let send_painted =
            self.desk.hits.iter().any(
                |hit| matches!(&hit.action, Action::ProjectPrompt(painted) if painted == &action),
            );
        let root = action.root;
        match action.intent {
            Intent::Send(text, launch, repository, files, mcp, _) => {
                if self.import_pending() {
                    self.show_import_send_blocked();
                    return;
                }
                if self.paste_pending() {
                    self.notice(Severity::Warning, "Not sent · paste was in progress");
                    return;
                }
                if text.trim().is_empty() && files.is_none() {
                    return;
                }
                if text.len() > demi_protocol::topics::MAX_TOPIC_TEXT_BYTES
                    || crate::app::text::classify_input(&text)
                        == crate::app::text::ComposerText::Shell
                {
                    self.project_draft_feedback(
                        Severity::Warning,
                        "Use a prompt of at most 64 KiB, not a shell command · draft kept",
                    );
                    return;
                }
                if self.run_project_slash(&text) {
                    return;
                }
                if let Some(reason) =
                    self.project_file_block(&root, &self.desk.lightweight.drafts[&root])
                {
                    self.project_draft_feedback(Severity::Warning, reason);
                    return;
                }
                if repository.is_some() && !self.project_repository_available() {
                    self.project_draft_feedback(
                        Severity::Warning,
                        "Repository binding unavailable · draft kept; nothing sent",
                    );
                    return;
                }
                if !launch.inherits() && !self.project_launch_options_supported() {
                    self.project_draft_feedback(
                        Severity::Warning,
                        "Explicit launch choices unavailable · draft kept; nothing sent",
                    );
                    return;
                }
                if let Some(reason) = self.project_mcp_block(&self.desk.lightweight.drafts[&root]) {
                    self.project_draft_feedback(Severity::Warning, reason);
                    return;
                }
                if !self.project_start_online(&root) {
                    self.project_draft_feedback(
                        Severity::Warning,
                        "Project start unavailable · draft kept",
                    );
                    return;
                }
                if !send_painted {
                    self.project_draft_feedback(
                        Severity::Warning,
                        "Project send not visible · review the draft and press Enter again",
                    );
                    return;
                }
                let operation_id = match crate::operation_id::new_id() {
                    Ok(id) => id,
                    Err(error) => {
                        self.notice(Severity::Error, error);
                        return;
                    }
                };
                let key = ProjectCreateStatusParams {
                    director_id: root.clone(),
                    operation_id,
                };
                let params = ProjectCreateParams {
                    director_id: root.clone(),
                    operation_id: key.operation_id.clone(),
                    text,
                    model: launch.model,
                    thinking: launch.thinking,
                    repository,
                    files: files.map(|files| *files),
                    mcp: mcp.map(|mcp| *mcp),
                };
                if self.queue(Work::ProjectCreate(params)) {
                    let draft = self
                        .desk
                        .lightweight
                        .drafts
                        .get_mut(&root)
                        .expect("action has draft");
                    draft.file_attempt = draft.file_attempt.wrapping_add(1);
                    draft.attempt = Some(Attempt::Waiting(key, action.visit));
                    draft.error = None;
                    draft.feedback = None;
                }
            }
            Intent::Check(operation_id) => {
                if !self.project_start_online(&root) || !self.command_worker_open() {
                    self.notice(Severity::Warning, "Status unavailable · no resend");
                    return;
                }
                if self.desk.lightweight.status_due.is_none() {
                    let key = ProjectCreateStatusParams {
                        director_id: root.clone(),
                        operation_id,
                    };
                    self.desk.lightweight.status_due = Some(key.clone());
                    self.desk
                        .lightweight
                        .drafts
                        .get_mut(&root)
                        .expect("action has draft")
                        .attempt = Some(Attempt::Held(key, Some(action.visit)));
                }
            }
            Intent::Open(lead, _) => {
                if !self.open_created_project(&root, &lead, false) {
                    self.link.lists_due |= self.link.connected;
                    self.notice(
                        Severity::Warning,
                        "Exact lead or handler not verified · check the Desk",
                    );
                }
            }
            Intent::Rename(lead, revision, name) => self.rename_project(root, lead, revision, name),
        }
        self.dirty = true;
    }

    pub(super) fn acknowledge_project_open(&mut self, id: &AgentId) {
        let Some(root) = self.director_root_for(id) else {
            return;
        };
        if self.desk_verified_lead(&root, id)
            && self
                .desk_row_agent(id)
                .is_some_and(|row| row.lightweight_name_revision.is_some())
            && let Some(draft) = self.desk.lightweight.drafts.get_mut(&root)
            && matches!(&draft.attempt, Some(Attempt::Created(receipt, _)) if &receipt.lead_id == id)
        {
            draft.attempt = None;
        }
    }

    pub(super) fn finish_created_prompt(&mut self, action: PromptAction) {
        if self.input_owner() == InputOwner::Desk
            && matches!(action.intent, Intent::Open(..))
            && self.project_prompt_action().as_ref() == Some(&action)
            && let Some(draft) = self.desk.lightweight.drafts.get_mut(&action.root)
        {
            // Acknowledging a confirmed creation is local. It cannot re-arm
            // the frozen prompt, and a separate stashed prompt remains here.
            draft.attempt = None;
            enter_insert(&mut draft.editor);
            self.dirty = true;
        }
    }

    pub(super) fn project_prompt_key(&mut self, key: KeyEvent) -> bool {
        if !self.project_prompt_page() {
            return false;
        }
        let press = key.kind == KeyEventKind::Press;
        if key.code == KeyCode::Char('d')
            && key.modifiers == KeyModifiers::ALT
            && self.project_prompt_root().is_some()
        {
            if press {
                self.remove_project_file();
            }
            return true;
        }
        if press && super::super::keys::is_prompt_stash_key(key) {
            if !self.project_repository_field_active() {
                self.stash_project_prompt();
            }
            return true;
        }
        if press
            && self.project_repository_field_active()
            && key.modifiers == KeyModifiers::CONTROL
            && key.code == KeyCode::Char('x')
        {
            self.clear_project_repository();
            return true;
        }
        if press
            && key.modifiers.is_empty()
            && key.code == KeyCode::Char('d')
            && let Some(action) = self
                .project_prompt_action()
                .filter(|a| matches!(a.intent, Intent::Open(..)))
        {
            self.finish_created_prompt(action);
            self.review_suffix_down = Some(key.code);
            return true;
        }
        let root = self.project_prompt_root().cloned();
        if self.project_repository_field_active()
            && press
            && key.modifiers.is_empty()
            && key.code == KeyCode::Enter
            && !self.popup.slash_chosen
            && self.project_repository_exact_directory()
        {
            self.commit_project_repository_field();
            return true;
        }
        if self.project_repository_field_active()
            && press
            && key.modifiers.is_empty()
            && key.code == KeyCode::Esc
        {
            self.cancel_project_repository_field();
            return true;
        }
        if self.project_draft_editor().is_some() {
            if self.route_composer_completion(key) {
                return true;
            }
            if !self.project_repository_field_active() {
                self.input_editor_key(key);
                return true;
            }
        }
        let result = if let Some(field) = root.as_ref().and_then(|root| {
            let draft = self.desk.lightweight.drafts.get_mut(root)?;
            draft
                .attempt
                .is_none()
                .then_some(draft.repository_field.as_mut())
                .flatten()
        }) {
            let before = (
                field.editor.text(),
                field.editor.cursor_offset(),
                field.editor.is_inserting(),
            );
            if field.quoted_directory_completed
                && key.code == KeyCode::Char(' ')
                && key.modifiers.is_empty()
            {
                // The completion leaves the caret inside the quote so typing
                // can descend. Space immediately after it exits completion;
                // do not turn it into a literal child named ` `.
                field
                    .editor
                    .handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
            }
            let result = field.editor.handle_key(key);
            if (
                field.editor.text(),
                field.editor.cursor_offset(),
                field.editor.is_inserting(),
            ) != before
            {
                field.revision += 1;
                field.quoted_directory_completed = false;
                self.reset_popup_choice();
            }
            result
        } else if root.is_none() && self.desk.lightweight.renaming.is_none() {
            self.desk.lightweight.rename.handle_key(key)
        } else if press && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Enter => Outcome::Submit(SubmitKind::Default),
                KeyCode::Esc => Outcome::Escape,
                _ => Outcome::Ignored,
            }
        } else {
            Outcome::Ignored
        };
        let repository_field = self.project_repository_field_active();
        match result {
            Outcome::Submit(SubmitKind::Default)
                if press && key.modifiers.is_empty() && repository_field =>
            {
                self.commit_project_repository_field();
            }
            Outcome::Submit(SubmitKind::Default)
                if press && key.modifiers.is_empty() && !repository_field =>
            {
                if let Some(action) = self.project_prompt_action() {
                    self.activate_project_prompt_action(action);
                }
            }
            Outcome::Escape if press && repository_field => {
                self.cancel_project_repository_field();
            }
            Outcome::Escape if press => self.desk_back(),
            Outcome::ExternalEditor if press && root.is_some() && !repository_field => {
                self.edit_unsent_project_externally()
            }
            Outcome::Yank(text) => self.yank(text),
            _ => {}
        }
        self.dirty = true;
        true
    }

    pub(in crate::app) fn project_draft_key(
        &mut self,
        edit: impl FnOnce(&mut Editor) -> Outcome,
    ) -> Outcome {
        let root = self
            .project_prompt_root()
            .cloned()
            .expect("new project address");
        let draft = self
            .desk
            .lightweight
            .drafts
            .get_mut(&root)
            .expect("editable project draft");
        let before = (
            draft.editor.text(),
            draft.editor.cursor_offset(),
            draft.editor.is_inserting(),
        );
        let outcome = edit(&mut draft.editor);
        let text = draft.editor.text();
        if (
            text.as_str(),
            draft.editor.cursor_offset(),
            draft.editor.is_inserting(),
        ) != (before.0.as_str(), before.1, before.2)
        {
            draft.revision += 1;
            if text != before.0 {
                draft.feedback = None;
            }
            self.reset_popup_choice();
        }
        outcome
    }

    pub(in crate::app) fn submit_project_prompt(&mut self) {
        if let Some(action) = self.project_prompt_action() {
            self.activate_project_prompt_action(action);
        }
    }

    pub(in crate::app) fn edit_unsent_project_externally(&mut self) {
        let Some((root, visit)) = self.project_prompt_stash_scope() else {
            return;
        };
        let Some((editor, revision)) = self.project_draft_editor() else {
            return;
        };
        let original = editor.text();
        self.redraw_after_external = true;
        let result = self.run_external_editor(&original);
        if !self.drain_feed()
            || self.input_owner() != InputOwner::Desk
            || self.project_prompt_root() != Some(&root)
            || self.desk.lightweight.visit != visit
            || self.project_draft_editor().map(|(_, rev)| rev) != Some(revision)
        {
            self.notice(
                Severity::Warning,
                "Project context changed · local editor result not applied",
            );
            return;
        }
        match result {
            Ok(text) if text != original => {
                self.project_draft_edit(|editor| editor.set_text(&text))
            }
            Ok(_) => {}
            Err(error) => self.project_draft_feedback(Severity::Error, error),
        }
    }

    pub(in crate::app) fn project_status_worker_closed(&mut self) {
        self.desk.lightweight.status_due = None;
        self.desk.lightweight.launch_options.clear();
        for draft in self.desk.lightweight.drafts.values_mut() {
            if let Some(Attempt::Held(_, checking)) = &mut draft.attempt {
                *checking = None;
            }
        }
    }

    pub(in crate::app) fn project_create_status_work(&mut self) -> Option<Work> {
        self.desk
            .lightweight
            .status_due
            .take()
            .map(|params| Work::DeskRead(DeskRead::ProjectCreateStatus(params)))
    }

    pub(in crate::app) fn project_create_dispatchable(&self, params: &ProjectCreateParams) -> bool {
        self.project_start_online(&params.director_id)
            && ((params.model.is_none() && params.thinking.is_none()) || self.project_launch_options_supported())
            && self.desk.lightweight.drafts.get(&params.director_id).is_some_and(|d| {
                matches!(&d.attempt, Some(Attempt::Waiting(key, _)) if key.operation_id == params.operation_id)
                    && d.editor.text() == params.text
                    && d.launch.model == params.model && d.launch.thinking == params.thinking
                    && d.repository == params.repository
                    && d.mcp.as_ref().map(|mcp| &mcp.selection) == params.mcp.as_ref()
                    && self.project_mcp_block(d).is_none()
                    && d.opening_files() == params.files
                    && self.project_file_block(&params.director_id, d).is_none()
                    && (params.repository.is_none() || self.project_repository_available())
            })
    }

    pub(in crate::app) fn project_create_done(
        &mut self,
        key: ProjectCreateStatusParams,
        result: OperationResult<ProjectCreated>,
    ) {
        let Some(draft) = self.desk.lightweight.drafts.get_mut(&key.director_id) else {
            return;
        };
        let Some(Attempt::Waiting(exact, visit)) = draft.attempt.as_ref() else {
            return;
        };
        if exact != &key {
            return;
        }
        let visit = *visit;
        let result = result.and_then(|created| {
            if exact_created(&key, &created) {
                Ok(created)
            } else {
                Err(OperationError::Unconfirmed(
                    "Creation receipt did not match the submission".into(),
                ))
            }
        });
        match result {
            Ok(created) => self.project_created(key, created, Some(visit)),
            Err(OperationError::Unconfirmed(error)) => {
                draft.attempt = Some(Attempt::Held(key.clone(), None));
                self.project_create_issue(&key, &error);
            }
            Err(error) => {
                draft.attempt = None;
                draft.mark_mcp_refusal(&error);
                // The Desk owns the pane; a transient chat toast alone is
                // not enough explanation for an editable refused draft.
                draft.error = Some(match &error {
                    OperationError::Refused(reason) => {
                        ("Start refused · draft kept", safe_inline(reason))
                    }
                    OperationError::NotAttempted(reason) => {
                        ("Start not attempted · draft kept", safe_inline(reason))
                    }
                    OperationError::Unconfirmed(_) => unreachable!("handled separately"),
                });
                self.desk_write_error("Project start", key.director_id, error, "Draft kept.");
            }
        }
        self.dirty = true;
    }

    pub(super) fn project_create_status_done(
        &mut self,
        key: ProjectCreateStatusParams,
        result: Result<DeskReadResult, String>,
    ) {
        let Some(draft) = self.desk.lightweight.drafts.get_mut(&key.director_id) else {
            return;
        };
        let Some(Attempt::Held(exact, Some(visit))) = &draft.attempt else {
            return;
        };
        if exact != &key {
            return;
        }
        let visit = *visit;
        draft.attempt = Some(Attempt::Held(key.clone(), None));
        match result {
            Ok(DeskReadResult::ProjectCreateStatus(Some(created)))
                if exact_created(&key, &created) =>
            {
                self.project_created(key, created, Some(visit));
            }
            Ok(DeskReadResult::ProjectCreateStatus(None)) => self.project_create_issue(
                &key,
                "No creation receipt yet; this does not prove the start was refused.",
            ),
            Err(error) => self.project_create_issue(&key, &error),
            _ => self.project_create_issue(&key, "Status did not match the exact start."),
        }
        self.dirty = true;
    }

    fn project_create_issue(&mut self, key: &ProjectCreateStatusParams, error: &str) {
        self.resolve_project_create_issue(&key.director_id, &key.operation_id);
        self.recovery(
            RecoveryOrigin::ProjectCreate(key.director_id.clone(), key.operation_id.clone()),
            Severity::Error,
            "Project start unconfirmed",
            format!("{error}\n\nDirector ID: {}\nOperation ID: {}\n\nDesk → n check start. Demi did not retry.", key.director_id, key.operation_id),
        );
    }

    fn project_created(
        &mut self,
        key: ProjectCreateStatusParams,
        created: ProjectCreated,
        visit: Option<u64>,
    ) {
        let Some(draft) = self.desk.lightweight.drafts.get_mut(&key.director_id) else {
            return;
        };
        // The durable receipt commits creation, not delivery. Keep a local
        // read-only copy, separate from all editable send/outbox paths.
        let copies = &mut self.desk.lightweight.first_prompts;
        if copies.len() == FIRST_PROMPT_COPIES {
            copies.pop_front();
        }
        copies.push_back(FirstPromptCopy {
            receipt: created.clone(),
            file_count: draft.file_count(),
            text: draft.editor.text(),
            launch: std::mem::take(&mut draft.launch),
            repository: draft.repository.take(),
        });
        draft.mcp = None;
        if let Some(files) = draft.files.take() {
            self.imports.forget_project_preview(&files.draft);
        }
        draft.editor = Editor::default();
        draft.revision += 1;
        draft.attempt = Some(Attempt::Created(created, visit));
        self.resolve_project_create_issue(&key.director_id, &key.operation_id);
        // The exact pushed row may have arrived before the receipt or may
        // still be in flight. Snapshot refresh is a read, not a replay.
        self.try_open_created_project();
        if self
            .desk
            .lightweight
            .drafts
            .get(&key.director_id)
            .is_some_and(|d| matches!(d.attempt, Some(Attempt::Created(..))))
        {
            self.link.lists_due |= self.link.connected;
            self.notice(Severity::Info, "Project created · open it from Desk");
        }
    }

    pub(in crate::app) fn try_open_created_project(&mut self) {
        if self.input_owner() != InputOwner::Desk {
            return;
        }
        let Some(root) = self.project_prompt_root().cloned() else {
            return;
        };
        let Some(draft) = self.desk.lightweight.drafts.get(&root) else {
            return;
        };
        let Some(Attempt::Created(created, Some(visit))) = &draft.attempt else {
            return;
        };
        if *visit == self.desk.lightweight.visit {
            let lead = created.lead_id.clone();
            self.open_created_project(&root, &lead, true);
        }
    }

    fn open_created_project(&mut self, root: &AgentId, lead: &AgentId, owner_only: bool) -> bool {
        if !self.project_start_online(root)
            || !self.desk_verified_lead(root, lead)
            || self
                .desk_row_agent(lead)
                .is_none_or(|r| r.lightweight_name_revision.is_none())
            || self.direct_ready_authority(lead).is_none_or(|a| {
                a.director_id != *root
                    || a.lead_id != *lead
                    || (owner_only && a.handler != ProjectHandler::Owner)
            })
        {
            return false;
        }
        if let Some(draft) = self.desk.lightweight.drafts.get_mut(root) {
            draft.attempt = None;
        }
        self.desk_open_chat(lead.clone());
        self.notice(
            Severity::Info,
            "Project created · check chat for first prompt",
        );
        true
    }

    pub(super) fn project_first_prompt(
        &self,
        root: &AgentId,
        lead: &AgentId,
    ) -> Option<(&ProjectCreated, &str)> {
        let copy = self.project_first_prompt_copy(root, lead)?;
        Some((&copy.receipt, &copy.text))
    }

    fn project_first_prompt_copy(
        &self,
        root: &AgentId,
        lead: &AgentId,
    ) -> Option<&FirstPromptCopy> {
        let copy = self
            .desk
            .lightweight
            .first_prompts
            .iter()
            .find(|copy| &copy.receipt.lead_id == lead)?;
        let receipt = &copy.receipt;
        (&receipt.lead_id == lead
            && &receipt.director_id == root
            && self.desk_verified_lead(root, lead)
            && self
                .desk_row_agent(lead)
                .is_some_and(|r| r.lightweight_name_revision.is_some()))
        .then_some(copy)
    }

    pub(super) fn open_project_first_prompt(&mut self, lead: &AgentId) {
        let Some(root) = self.desk.root.as_ref() else {
            return;
        };
        let Some(copy) = self.project_first_prompt_copy(root, lead) else {
            return;
        };
        let FirstPromptCopy {
            receipt,
            file_count,
            text,
            launch,
            repository,
        } = copy;
        let title = self.agent_name(lead);
        let file_details = if *file_count == 0 {
            String::new()
        } else {
            format!("\n\nFiles submitted: {file_count} (not included in this copy)")
        };
        let launch_details = if launch.inherits() {
            String::new()
        } else {
            let requested_model = launch.model.as_deref().unwrap_or("Inherit");
            let requested_thinking = launch.thinking.as_deref().unwrap_or("Inherit");
            let mut details = format!(
                "\n\nRequested model: {requested_model}\nRequested thinking: {requested_thinking}"
            );
            if self.project_start_online(root)
                && let Some(row) = self.desk_row_agent(lead)
            {
                if let Lifecycle::Failed { message } = &row.lifecycle {
                    details.push_str(&format!("\nLead failed: {}", safe_inline(message)));
                } else if matches!(row.lifecycle, Lifecycle::Running)
                    && row.status != demi_protocol::agent::RunStatus::Starting
                {
                    // Distinguish the current record from the launch request;
                    // this is not proof of opening delivery or subsequent use.
                    let model = row.model.as_deref().unwrap_or("Not recorded");
                    let thinking = row.thinking.as_deref().unwrap_or("Not recorded");
                    details.push_str(&format!(
                        "\nCurrent lead record: {} · {}",
                        safe_inline(model),
                        safe_inline(thinking)
                    ));
                }
            }
            details
        };
        let repository_details = repository
            .as_deref()
            .map_or_else(String::new, |path| format!("\n\nRepository source: {path}"));
        self.message.open_notice_snapshot(crate::app::message::message_text(&format!(
            "First prompt for {title}\n\nCreated under {}. This receipt does not confirm delivery. Check the lead’s chat and held input before sending anything again.\n\nOperation ID: {}{repository_details}{launch_details}{file_details}\n\nLocal read-only copy:\n{text}",
            receipt.director_id, receipt.operation_id,
        )));
        self.dirty = true;
    }

    pub(super) fn project_rename_target(&self) -> Option<(AgentId, u64)> {
        let root = self.desk.root.as_ref()?;
        let lead = match self.desk.page()? {
            Page::Overview(lead) => lead,
            Page::Projects if self.desk.selection_visible => match self.desk.selected()? {
                RowId::Lead(lead) => lead,
                _ => return None,
            },
            _ => return None,
        };
        (self.project_start_online(root) && self.desk_verified_lead(root, lead)).then_some(())?;
        Some((
            lead.clone(),
            self.desk_row_agent(lead)?.lightweight_name_revision?,
        ))
    }

    pub(super) fn open_project_rename(&mut self) {
        let Some((lead, revision)) = self.project_rename_target() else {
            return;
        };
        let name = self.agent_name(&lead);
        self.desk_open(Page::RenameProject(lead.clone(), revision), None, true);
        if self.desk.page() == Some(&Page::RenameProject(lead, revision)) {
            self.desk.lightweight.rename = Editor::default();
            self.desk.lightweight.rename.set_text(&name);
            enter_insert(&mut self.desk.lightweight.rename);
        }
    }

    fn rename_project(&mut self, root: AgentId, lead: AgentId, revision: u64, name: String) {
        if !self.project_start_online(&root)
            || !self.desk_verified_lead(&root, &lead)
            || self
                .desk_row_agent(&lead)
                .and_then(|r| r.lightweight_name_revision)
                != Some(revision)
        {
            self.notice(Severity::Warning, "Project name changed · reopen rename");
            return;
        }
        let name = name.trim();
        if name == self.agent_name(&lead) {
            self.desk_back();
            return;
        }
        if name.is_empty() || name.chars().any(char::is_control) {
            self.notice(Severity::Warning, "Use a single-line project name");
            return;
        }
        let params = ProjectRenameParams {
            director_id: root,
            lead_id: lead,
            expected_name_revision: revision,
            name: name.into(),
        };
        if self.queue(Work::DeskWrite(DeskWrite::RenameProject(params.clone()))) {
            self.desk.lightweight.renaming = Some((params, self.desk.lightweight.visit));
        }
    }

    pub(super) fn project_rename_done(
        &mut self,
        params: ProjectRenameParams,
        result: OperationResult<DeskWriteResult>,
    ) {
        let Some((_, visit)) = self
            .desk
            .lightweight
            .renaming
            .take_if(|(sent, _)| sent == &params)
        else {
            return;
        };
        let result = result.and_then(|r| match r {
            DeskWriteResult::ProjectRenamed(ProjectRenamed {
                director_id,
                lead_id,
                name,
                name_revision,
            }) if director_id == params.director_id
                && lead_id == params.lead_id
                && name == params.name
                && name_revision > params.expected_name_revision =>
            {
                Ok(())
            }
            _ => Err(OperationError::Unconfirmed(
                "Rename receipt did not match the project".into(),
            )),
        });
        self.link.lists_due |= self.link.connected;
        match result {
            Ok(()) => {
                if visit == self.desk.lightweight.visit
                    && self.input_owner() == InputOwner::Desk
                    && self.desk.root.as_ref() == Some(&params.director_id)
                    && self.desk.page()
                        == Some(&Page::RenameProject(
                            params.lead_id.clone(),
                            params.expected_name_revision,
                        ))
                {
                    self.desk_back();
                }
                self.notice(Severity::Info, "Project renamed");
            }
            Err(error) => self.desk_write_error(
                "Project rename",
                params.lead_id,
                error,
                "Check the project name before another rename.",
            ),
        }
    }

    pub(in crate::app) fn exit_project_prompt_drafts(&self) -> Vec<(String, String)> {
        let mut local = Vec::new();
        for (root, draft) in &self.desk.lightweight.drafts {
            let name = self.desk_agent_label(root, 16);
            if !draft.editor.text().is_empty()
                || draft.file_count() > 0
                || !draft.launch.inherits()
                || draft.mcp.is_some()
                || draft.repository.is_some()
            {
                local.push((
                    format!("project draft:{}", root.0),
                    format!("{name} · project draft"),
                ));
            }
            if draft.stash.is_some() {
                local.push((
                    format!("project stash:{}", root.0),
                    format!("{name} · project stash"),
                ));
            }
        }
        if let Some(Page::RenameProject(lead, _)) = self.desk.page()
            && !self.desk.lightweight.rename.text().is_empty()
            && self.desk.lightweight.rename.text() != self.agent_name(lead)
        {
            local.push((
                format!("project rename:{}", lead.0),
                "Project rename draft".into(),
            ));
        }
        local
    }

    pub(in crate::app) fn exit_project_create_checks(&self) -> Vec<(AgentId, String)> {
        let queued = match &self.pending {
            Some(Work::ProjectCreate(p)) => Some(p.operation_id.as_str()),
            _ => None,
        };
        let mut keys = Vec::new();
        for draft in self.desk.lightweight.drafts.values() {
            if let Some(Attempt::Held(key, _) | Attempt::Waiting(key, _)) = &draft.attempt
                && queued != Some(key.operation_id.as_str())
            {
                keys.push((key.director_id.clone(), key.operation_id.clone()));
            }
        }
        keys.sort();
        keys
    }

    fn draw_unsent_project(&mut self, frame: &mut Frame<'_>, mut area: Rect, root: &AgentId) {
        let current = self.project_start_online(root);
        let draft = &self.desk.lightweight.drafts[root];
        let labels = self.launch_labels(&draft.launch);
        let action = (self.input_owner() == InputOwner::Desk)
            .then(|| self.project_prompt_action())
            .flatten();
        let stashed = draft.stash.is_some();
        let has_choice = !draft.launch.inherits();
        let available = self.project_launch_controls_available();
        let stale_choices = has_choice && !self.project_launch_options_supported();
        let stale_repository = draft.repository.is_some() && !self.project_repository_available();
        let mcp_block = self.project_mcp_block(draft);
        let panel = self.project_mcp_panel_active();
        let repository_field = self.project_repository_field_active();
        let file_block = self.project_file_block(root, draft);
        let state = if let Some(reason) = file_block {
            Some((reason, theme::ATTENTION))
        } else if stale_repository {
            Some((
                "Repository binding unavailable · draft kept",
                theme::ATTENTION,
            ))
        } else if stale_choices {
            Some(("Launch choices unavailable · draft kept", theme::ATTENTION))
        } else if let Some(reason) = mcp_block {
            (!panel).then_some((reason, theme::ATTENTION))
        } else if let Some((error, _)) = draft.error.as_ref() {
            Some((*error, theme::ATTENTION))
        } else if !current {
            Some(("Offline or refreshing · draft kept", theme::MUTED))
        } else {
            None
        };
        if let Some((state, style)) = state {
            draw_desk_note(frame, take_rows(&mut area, 1), Line::styled(state, style));
        }
        if let Some(files) = &draft.files
            && !files.refs.is_empty()
            && !area.is_empty()
        {
            let line = if repository_field {
                file_count_line(files.refs.len())
            } else {
                self.project_attachment_label(&files.draft, &files.refs)
                    .expect("nonempty")
            };
            draw_desk_note(frame, take_rows(&mut area, 1), line);
        }
        if !area.is_empty() && (self.project_repository_available() || draft.repository.is_some()) {
            let row = take_rows(&mut area, 1);
            let source = draft.repository.as_deref();
            let clickable = self.project_repository_controls_available() && !repository_field;
            let width = usize::from(row.width);
            let mut line = repository_source_line(source, row.width);
            let hint_width = "/repo".width();
            let show_hint = clickable && line.width() + 1 + hint_width <= width;
            if show_hint {
                let padding = width.saturating_sub(line.width() + hint_width);
                line.spans.extend([
                    Span::raw(" ".repeat(padding)),
                    Span::styled("/repo", theme::FOOTER_BADGE),
                ]);
            }
            draw_desk_note(frame, row, line);
            if clickable {
                self.desk.hits.push(Hit {
                    area: row,
                    action: Action::ProjectRepository(root.clone(), self.desk.lightweight.visit),
                });
            }
        }
        if area.height >= 7 {
            let notice = draft
                .error
                .as_ref()
                .map(|(_, detail)| Line::styled(detail.clone(), theme::ATTENTION));
            let feedback = draft.feedback.as_ref().map(|(severity, detail)| {
                let style = match severity {
                    Severity::Info => theme::MUTED,
                    Severity::Warning => theme::ATTENTION,
                    Severity::Error => theme::ERROR,
                };
                Line::from(crate::app::surface::literal(detail, style))
            });
            for ((kind, label, command), value) in [
                (PickerKind::Model, "Model", "/model"),
                (PickerKind::Thinking, "Thinking", "/thinking"),
            ]
            .into_iter()
            .zip(labels)
            {
                let row = take_rows(&mut area, 1);
                let width = usize::from(row.width);
                let value = if !self.project_launch_options_supported() && !has_choice {
                    "Inherit · options unavailable".to_owned()
                } else {
                    value
                };
                let line = Line::from(vec![
                    Span::styled(format!("{label}: "), theme::ACCENT),
                    Span::styled(value, theme::OWNER),
                ]);
                let command = if available && width > line.width() + command.width() {
                    command
                } else {
                    ""
                };
                let mut line = demi_render::wrap::truncate(line, width);
                if !command.is_empty() {
                    line.spans.extend([
                        Span::raw(" ".repeat(width.saturating_sub(line.width() + command.width()))),
                        Span::styled(command, theme::FOOTER_BADGE),
                    ]);
                }
                draw_desk_note(frame, row, line);
                if available && !repository_field && width >= label.width() + 3 {
                    self.desk.hits.push(Hit {
                        area: row,
                        action: Action::ProjectLaunch(
                            root.clone(),
                            self.desk.lightweight.visit,
                            kind,
                        ),
                    });
                }
            }
            let reset = stale_choices.then(|| {
                Line::styled(
                    "Clear with /model inherit or /thinking inherit",
                    theme::MUTED,
                )
            });
            if let Some(notice) = feedback.or(reset).or(notice)
                && mcp_block.is_none()
                && area.height >= 5
            {
                let lines = demi_render::wrap::wrap_line(notice, usize::from(area.width));
                let rows = lines.len().min(2) as u16;
                frame.render_widget(Paragraph::new(lines), take_rows(&mut area, rows));
            }
        }
        if repository_field && !area.is_empty() {
            draw_desk_note(
                frame,
                take_rows(&mut area, 1),
                Line::styled("Repository path · @ completes", theme::MUTED),
            );
        }
        if area.is_empty() {
            return;
        }
        // Empty transcript, then the same bounded, bottom-fixed editor used
        // by General. Reserve enough blank space for the shared popup.
        let transfer = if repository_field {
            None
        } else if self.paste_pending() {
            Some(Line::styled("Pasting · not sent", theme::RUNNING))
        } else {
            draft
                .files
                .as_ref()
                .and_then(|files| self.project_import_label(&files.draft, usize::from(area.width)))
        };
        let width = editor::composer_content_width(area.width);
        let draft = self
            .desk
            .lightweight
            .drafts
            .get_mut(root)
            .expect("editable draft");
        let editor = if repository_field {
            &mut draft
                .repository_field
                .as_mut()
                .expect("active repository field")
                .editor
        } else {
            &mut draft.editor
        };
        editor.set_viewport_width(width);
        let desired = editor::composer_desired_height(
            editor,
            area.width,
            crate::app::EDITOR_MAX_CONTENT_ROWS,
        );
        let mode = editor::composer_mode(editor);
        let controls = u16::from(area.height >= 3 && !panel);
        let reserve = if panel {
            // At 40 columns allow up to three focused name lines, even
            // when a long draft would otherwise claim the extra rows.
            area.height.saturating_sub(controls + 1).min(10)
        } else if area.height >= 8 {
            4
        } else {
            0
        };
        let height = desired
            .min(area.height.saturating_sub(controls + reserve))
            .max(1)
            .min(area.height);
        let blank_rows = area.height.saturating_sub(height + controls);
        let transcript = take_rows(&mut area, blank_rows);
        self.hit_rects.transcript_inner = transcript;
        let input = take_rows(&mut area, height);
        self.paint_composer_editor(frame, input, true);
        if self.input_owner() == InputOwner::Desk && input.height >= 2 {
            if !repository_field
                && let Some((editor, revision)) = self.project_draft_editor()
                && editor.is_inserting()
            {
                self.hit_rects.project_input =
                    Some((root.clone(), self.desk.lightweight.visit, revision));
            }
            let popup = self.draw_slash_popup(frame, input, None);
            if let Some(hint) = transfer.or(popup) {
                draw_desk_note(frame, Rect::new(input.x, input.y, input.width, 1), hint);
            }
        }
        if panel {
            self.draw_panel(frame, input, transcript.y);
            return;
        }
        // The launch picker owns Enter. Don't advertise Send beneath it.
        if controls != 0 && self.input_owner() != InputOwner::Picker {
            let width = usize::from(area.width);
            let button = if !repository_field
                && current
                && !stale_choices
                && !stale_repository
                && mcp_block.is_none()
                && file_block.is_none()
                && !self.import_pending()
                && !self.paste_pending()
            {
                "Enter send"
            } else {
                ""
            };
            let hint = if repository_field {
                " · Enter · ^X clear · Esc"
            } else if stashed {
                " · Stashed"
            } else {
                ""
            };
            let line = Line::from([mode.spans, vec![Span::styled(hint, theme::ACCENT)]].concat());
            let action_width = u16::try_from(button.width() + 1).unwrap_or(0);
            let button_visible =
                !button.is_empty() && width > line.width() + usize::from(action_width);
            let left = Rect::new(
                area.x,
                area.y,
                area.width
                    .saturating_sub(if button_visible { action_width } else { 0 }),
                1,
            );
            draw_desk_note(frame, left, line);
            if button_visible {
                self.desk_line(
                    frame,
                    Rect::new(left.right(), area.y, action_width, 1),
                    button,
                    "",
                    false,
                    action.map(Action::ProjectPrompt),
                );
            }
        }
    }

    pub(super) fn draw_project_prompt(
        &mut self,
        frame: &mut Frame<'_>,
        mut area: Rect,
        page: &Page,
    ) {
        let Some(root) = self.desk.root.clone() else {
            return;
        };
        let info = match page {
            Page::NewProject => format!(
                "Under {}",
                self.desk_agent_label(&root, usize::from(area.width).saturating_sub(6))
            ),
            Page::RenameProject(lead, _) => format!(
                "Name for {}",
                self.desk_agent_label(lead, usize::from(area.width).saturating_sub(9))
            ),
            _ => return,
        };
        self.desk_line(frame, take_rows(&mut area, 1), &info, "", false, None);
        if self.project_draft_editor().is_some() {
            self.draw_unsent_project(frame, area, &root);
            return;
        }
        if self.project_draft_editor().is_none()
            && matches!(page, Page::NewProject)
            && let Some(draft) = self.desk.lightweight.drafts.get(&root)
        {
            if draft.file_count() > 0 {
                draw_desk_note(
                    frame,
                    take_rows(&mut area, 1),
                    file_count_line(draft.file_count()),
                );
            }
            let repository = draft.repository.clone().or_else(|| match &draft.attempt {
                Some(Attempt::Created(created, _)) => self
                    .desk_row_agent(&created.lead_id)
                    .and_then(|row| row.project_repository.clone()),
                _ => None,
            });
            if let Some(repository) = repository {
                let row = take_rows(&mut area, 1);
                draw_desk_note(
                    frame,
                    row,
                    repository_source_line(Some(&repository), row.width),
                );
            }
        }
        let current = self.project_start_online(&root);
        let action = self.project_prompt_action();
        let owns_input = self.input_owner() == InputOwner::Desk;
        let (editor, state, button, editable, stash, detail) = match page {
            Page::NewProject => {
                let Some(draft) = self.desk.lightweight.drafts.get_mut(&root) else {
                    return;
                };
                let (state, button) = match &draft.attempt {
                    None if draft.error.is_some() => (
                        Some(draft.error.as_ref().expect("has inline error").0),
                        if current { "Enter send" } else { "" },
                    ),
                    None if !current => (Some("Offline or refreshing · draft kept"), ""),
                    None => (None, "Enter send"),
                    Some(Attempt::Waiting(..)) => (Some("Starting · waiting for a receipt"), ""),
                    Some(Attempt::Held(_, Some(_))) => (Some("Reading status · no resend"), ""),
                    Some(Attempt::Held(..)) => (
                        Some("Start not confirmed · no resend"),
                        "Enter check status",
                    ),
                    Some(Attempt::Created(..)) => (
                        Some("Created · check chat for first prompt"),
                        "Enter open project",
                    ),
                };
                (
                    &mut draft.editor,
                    state,
                    button,
                    draft.attempt.is_none(),
                    draft.stash.is_some(),
                    draft.error.as_ref().map(|(_, error)| error.as_str()),
                )
            }
            Page::RenameProject(..) => {
                let pending = self.desk.lightweight.renaming.is_some();
                (
                    &mut self.desk.lightweight.rename,
                    Some(if pending {
                        "Waiting for rename receipt"
                    } else {
                        "Chat and handler stay the same"
                    }),
                    if pending { "" } else { "Enter rename" },
                    !pending,
                    false,
                    None,
                )
            }
            _ => return,
        };
        if let Some(state) = state {
            let status = take_rows(&mut area, 1);
            draw_desk_note(
                frame,
                status,
                Line::styled(
                    state,
                    if detail.is_some() {
                        theme::ATTENTION
                    } else {
                        theme::MUTED
                    },
                ),
            );
        }
        if let Some(detail) = detail
            && area.height > 6
            && area.width > 0
        {
            let lines = demi_render::wrap::wrap_line(
                Line::styled(detail.to_owned(), theme::ATTENTION),
                usize::from(area.width),
            );
            let rows = lines.len().min(3) as u16;
            frame.render_widget(Paragraph::new(lines), take_rows(&mut area, rows));
        }
        let rows = area.height.saturating_sub(2);
        let body = take_rows(&mut area, rows);
        if !body.is_empty() {
            editor.set_viewport_width(editor::composer_content_width(body.width));
            let mode = editor::composer_mode(editor);
            if let Some(cursor) =
                editor::draw_composer(editor, body, frame.buffer_mut(), theme::ACCENT)
                && editable
                && owns_input
            {
                frame.set_cursor_position(cursor);
            }
            if editable {
                let hint = if stash {
                    "Stashed · Space c s"
                } else if editor.is_inserting() {
                    "Esc normal"
                } else {
                    "Space c s stash · ? keys"
                };
                draw_desk_note(
                    frame,
                    take_rows(&mut area, 1),
                    Line::from([mode.spans, vec![Span::raw(format!("  {hint}"))]].concat()),
                );
            }
        }
        if !button.is_empty() {
            let mut controls = take_rows(&mut area, 1);
            if controls.width >= 27
                && let Some(done) = action
                    .as_ref()
                    .filter(|a| matches!(a.intent, Intent::Open(..)))
            {
                controls.width -= 7;
                let done_area = Rect::new(controls.right() + 1, controls.y, 6, controls.height);
                self.desk_line(
                    frame,
                    done_area,
                    "d done",
                    "",
                    false,
                    Some(Action::DoneProjectPrompt(done.clone())),
                );
            }
            self.desk_line(
                frame,
                controls,
                button,
                "",
                false,
                action.map(Action::ProjectPrompt),
            );
        }
    }
}

fn file_count_line(count: usize) -> Line<'static> {
    let noun = if count == 1 { "file" } else { "files" };
    Line::styled(format!("{count} {noun} in first prompt"), theme::OWNER)
}

pub(super) fn repository_source_line(repository: Option<&str>, width: u16) -> Line<'static> {
    let label = "Repository · ";
    let value = repository.unwrap_or("none");
    let tail = if repository.is_some() {
        super::super::inbox::compact_tail(value, usize::from(width).saturating_sub(label.width()))
    } else {
        value.into()
    };
    Line::from(vec![
        Span::styled(label, theme::ACCENT),
        Span::styled(tail, theme::OWNER),
    ])
}

fn enter_insert(editor: &mut Editor) {
    if !editor.is_inserting() {
        editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    }
}

pub(super) fn repository_path(
    raw: &str,
    launch_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<String, String> {
    if raw.chars().any(crate::literal::inline_control) {
        return Err(REPOSITORY_PATH_LINE_ERROR.into());
    }
    // A leading @ or quote marks a reference, so whitespace after the
    // reference is syntax. An unmarked path is literal: trimming can select
    // a different checkout, not just make its spelling prettier.
    let mut value = raw.strip_prefix('@').map_or(raw, |reference| {
        reference.trim_end_matches(char::is_whitespace)
    });
    if value.starts_with(['"', '\'']) {
        let quoted = value.trim_end_matches(char::is_whitespace);
        let opening = value.chars().next().expect("opening quote");
        if quoted.len() < 2 || !quoted.ends_with(opening) {
            return Err("close the quoted repository path".into());
        }
        value = crate::app::text::unquote_path(quoted);
    }
    if value.is_empty() {
        return Err("choose a directory path".into());
    }
    let mut path = if value == "~" || value.starts_with("~/") {
        let home = home.ok_or_else(|| "home directory unavailable".to_owned())?;
        if value == "~" {
            home.to_path_buf()
        } else {
            let rest = value.strip_prefix("~/").expect("matched `~/` above");
            if rest.starts_with('/') {
                return Err("use one ~/ prefix without a second leading slash".into());
            }
            home.join(rest)
        }
    } else if value.starts_with('~') {
        return Err("use an absolute path or ~/ path".into());
    } else {
        PathBuf::from(value)
    };
    if !path.is_absolute() {
        let mut base = launch_dir
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .ok_or_else(|| "launch directory unavailable".to_owned())?;
        if !base.is_absolute() {
            base = std::env::current_dir()
                .map_err(|_| "launch directory unavailable".to_owned())?
                .join(base);
        }
        path = base.join(path);
    }
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "path is not valid UTF-8".into())
}

fn exact_created(key: &ProjectCreateStatusParams, created: &ProjectCreated) -> bool {
    created.director_id == key.director_id
        && created.operation_id == key.operation_id
        && created.lead_id != created.director_id
        && !created.lead_id.0.is_empty()
}
