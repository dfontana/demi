//! Owner-only lightweight project composer. A local draft is not an agent
//! and a creation receipt proves neither prompt delivery nor live authority.
use std::collections::{HashMap, VecDeque};

use crossterm::event::KeyModifiers;
use demi_protocol::project::{
    ProjectCreateParams, ProjectCreateStatusParams, ProjectCreated, ProjectRenameParams,
    ProjectRenamed,
};

use super::*;
use crate::app::InputOwner;
use crate::app::host::{DeskRead, DeskReadResult};
use crate::editor::{self, Editor, Outcome, StashedPrompt, SubmitKind};

// Local recovery only: never persist this private text or grow a second log.
const FIRST_PROMPT_COPIES: usize = 32;

#[derive(Default)]
pub(super) struct Projects {
    supported: bool,
    visit: u64,
    drafts: HashMap<AgentId, Draft>,
    first_prompts: VecDeque<(ProjectCreated, String)>,
    rename: Editor,
    renaming: Option<(ProjectRenameParams, u64)>,
    status_due: Option<ProjectCreateStatusParams>,
}

#[derive(Default)]
struct Draft {
    editor: Editor,
    stash: Option<StashedPrompt>,
    attempt: Option<Attempt>,
    error: Option<(&'static str, String)>,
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
    Send(String),
    Check(String),
    Open(AgentId, String),
    Rename(AgentId, u64, String),
}

impl App {
    pub(in crate::app) fn set_lightweight_projects_available(&mut self, available: bool) {
        self.desk.lightweight.supported = available;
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
            let draft = self.desk.lightweight.drafts.entry(root).or_default();
            if draft.attempt.is_none() {
                enter_insert(&mut draft.editor);
            }
        }
    }

    fn project_prompt_root(&self) -> Option<&AgentId> {
        (self.desk_is_open() && self.desk.page() == Some(&Page::NewProject))
            .then_some(self.desk.root.as_ref())
            .flatten()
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
                if let Some(root) = &self.desk.root
                    && let Some(draft) = self.desk.lightweight.drafts.get_mut(root)
                {
                    if let Some(Attempt::Created(_, auto_visit)) = draft.attempt.as_mut() {
                        *auto_visit = None;
                    }
                    if draft.attempt.is_none()
                        && draft.stash.is_none()
                        && draft.editor.text().is_empty()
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
            Some(draft) if !draft.editor.text().is_empty() || draft.stash.is_some() => {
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
        let draft = self
            .desk
            .lightweight
            .drafts
            .get_mut(&root)
            .expect("scope has draft");
        let (severity, message) = if draft.editor.text().is_empty() {
            if let Some(stash) = draft.stash.take() {
                draft.editor.restore_prompt(stash);
                (Severity::Info, "Project draft restored")
            } else {
                (Severity::Info, "Nothing to stash")
            }
        } else if draft.stash.is_some() {
            (
                Severity::Warning,
                "Both drafts kept · restore into an empty editor",
            )
        } else {
            draft.stash = draft.editor.stash_prompt();
            (Severity::Info, "Project draft stashed")
        };
        self.notice(severity, message);
    }

    pub(in crate::app) fn project_prompt_paste(&mut self, text: &str) -> bool {
        if let Some(root) = self.project_prompt_root().cloned() {
            if let Some(draft) = self.desk.lightweight.drafts.get_mut(&root)
                && draft.attempt.is_none()
            {
                draft.editor.paste(text);
            }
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
        if let Some(root) = self.project_prompt_root() {
            if self.desk.lightweight.drafts.get(root)?.attempt.is_some() {
                Some((
                    "Project start status",
                    &[
                        ("Enter", "Check status / open exact project"),
                        ("d", "After confirmed creation: done, keep stash"),
                        ("Esc", "Back · keep the check"),
                        ("Space l", "Inspect Issues"),
                    ],
                ))
            } else {
                Some((
                    "New project",
                    &[
                        ("Enter", "Send to start a project"),
                        ("Ctrl+j", "Newline"),
                        ("Esc", "Normal, then back · draft kept"),
                        ("Space c s", "Stash / restore in Normal"),
                        ("Space q", "Review quit in Normal"),
                    ],
                ))
            }
        } else {
            Some((
                "Rename project",
                &[
                    ("Enter", "Rename this exact project"),
                    ("Esc", "Normal, then back"),
                    ("i", "Enter Insert"),
                ],
            ))
        }
    }

    fn project_prompt_action(&self) -> Option<PromptAction> {
        let root = self.desk.root.as_ref()?;
        let intent = match self.desk.page()? {
            Page::NewProject => {
                let draft = self.desk.lightweight.drafts.get(root)?;
                match &draft.attempt {
                    None => Intent::Send(draft.editor.text()),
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
        let root = action.root;
        match action.intent {
            Intent::Send(text) => {
                if text.trim().is_empty() {
                    return;
                }
                if text.len() > demi_protocol::topics::MAX_TOPIC_TEXT_BYTES
                    || text.trim_start().starts_with('!')
                {
                    self.notice(
                        Severity::Warning,
                        "Use a prompt of at most 64 KiB, not a shell command · draft kept",
                    );
                    return;
                }
                // Do not invoke a slash command or assume a slash-prefixed
                // token is one. The daemon knows its configured harness's catalog.
                if !self.project_start_online(&root) {
                    self.notice(Severity::Warning, "Project start unavailable · draft kept");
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
                };
                if self.queue(Work::ProjectCreate(params)) {
                    let draft = self
                        .desk
                        .lightweight
                        .drafts
                        .get_mut(&root)
                        .expect("action has draft");
                    draft.attempt = Some(Attempt::Waiting(key, action.visit));
                    draft.error = None;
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
        if press && super::super::keys::is_prompt_stash_key(key) {
            self.stash_project_prompt();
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
        let editor = if let Some(root) = root {
            self.desk
                .lightweight
                .drafts
                .get_mut(&root)
                .filter(|d| d.attempt.is_none())
                .map(|d| &mut d.editor)
        } else {
            self.desk
                .lightweight
                .renaming
                .is_none()
                .then_some(&mut self.desk.lightweight.rename)
        };
        let result = if let Some(editor) = editor {
            editor.handle_key(key)
        } else if press && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Enter => Outcome::Submit(SubmitKind::Default),
                KeyCode::Esc => Outcome::Escape,
                _ => Outcome::Ignored,
            }
        } else {
            Outcome::Ignored
        };
        match result {
            Outcome::Submit(SubmitKind::Default) if press && key.modifiers.is_empty() => {
                if let Some(action) = self.project_prompt_action() {
                    self.activate_project_prompt_action(action);
                }
            }
            Outcome::Escape if press => self.desk_back(),
            Outcome::Yank(text) => self.yank(text),
            _ => {}
        }
        self.dirty = true;
        true
    }

    pub(in crate::app) fn project_status_worker_closed(&mut self) {
        self.desk.lightweight.status_due = None;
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
            && self.desk.lightweight.drafts.get(&params.director_id).is_some_and(|d| {
                matches!(&d.attempt, Some(Attempt::Waiting(key, _)) if key.operation_id == params.operation_id)
                    && d.editor.text() == params.text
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
        copies.push_back((created.clone(), draft.editor.text()));
        draft.editor = Editor::default();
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
        let (receipt, text) = self
            .desk
            .lightweight
            .first_prompts
            .iter()
            .find(|(receipt, _)| &receipt.lead_id == lead)?;
        (&receipt.lead_id == lead
            && &receipt.director_id == root
            && self.desk_verified_lead(root, lead)
            && self
                .desk_row_agent(lead)
                .is_some_and(|r| r.lightweight_name_revision.is_some()))
        .then_some((receipt, text.as_str()))
    }

    pub(super) fn open_project_first_prompt(&mut self, lead: &AgentId) {
        let Some(root) = self.desk.root.as_ref() else {
            return;
        };
        let Some((receipt, text)) = self.project_first_prompt(root, lead) else {
            return;
        };
        let title = self.agent_name(lead);
        self.message.open_notice_snapshot(crate::app::message::message_text(&format!(
            "First prompt for {title}\n\nCreated under {}. This receipt does not confirm delivery. Check the lead’s chat and held input before sending anything again.\n\nOperation ID: {}\n\nLocal read-only copy:\n{text}",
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
            if !draft.editor.text().is_empty() {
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
                        draft.error.as_ref().expect("has inline error").0,
                        if current { "Enter send" } else { "" },
                    ),
                    None if !current => ("Offline or refreshing · draft kept", ""),
                    None => ("Unsent · no repository or workspace", "Enter send"),
                    Some(Attempt::Waiting(..)) => ("Starting · waiting for a receipt", ""),
                    Some(Attempt::Held(_, Some(_))) => ("Reading status · no resend", ""),
                    Some(Attempt::Held(..)) => {
                        ("Start not confirmed · no resend", "Enter check status")
                    }
                    Some(Attempt::Created(..)) => (
                        "Created · check chat for first prompt",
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
                    if pending {
                        "Waiting for rename receipt"
                    } else {
                        "Chat and handler stay the same"
                    },
                    if pending { "" } else { "Enter rename" },
                    !pending,
                    false,
                    None,
                )
            }
            _ => return,
        };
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

fn enter_insert(editor: &mut Editor) {
    if !editor.is_inserting() {
        editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    }
}

fn exact_created(key: &ProjectCreateStatusParams, created: &ProjectCreated) -> bool {
    created.director_id == key.director_id
        && created.operation_id == key.operation_id
        && created.lead_id != created.director_id
        && !created.lead_id.0.is_empty()
}
