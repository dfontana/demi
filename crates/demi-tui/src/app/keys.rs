use super::help::{LeaderAction, LeaderMenu, LeaderState};
use super::host::HostAction;
use super::message::Severity;
use super::text::{slash_parts, unquote_path};
use super::{
    App, AtState, AttachAtQuit, Confirmation, ConfirmationKind, DirectorCreateDialog,
    ExternalEditorTarget, Focus, HISTORY, InputOwner, LEADER_TIMEOUT, Listing, NO_AGENT_SELECTED,
    NO_THINKING_LEVELS, PAGE_ROWS, PendingPicker, PickerIntent, PickerKind, Submission,
    UNKNOWN_LEADER_KEY, is_slash_command_prefix, may_dequeue, model_query_from_draft,
};
use crate::editor::{Outcome, SubmitKind};
use crate::files;
use crate::files::{AtToken, Entry, Query};
use crate::terminal::input_key;
use crate::worker::{Work, Worker, spawn_listing};
use crossterm::event::KeyCode as CrosstermKeyCode;
use crossterm::event::{KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::Role;
use demi_protocol::control::{AgentCommand, AgentControl, CommandAction, ModelsResult};
use demi_protocol::daemon::{SendMode, StopMode};
use demi_protocol::ids::AgentId;
use std::collections::hash_map::Entry as MapEntry;
use std::sync::mpsc::TryRecvError;
use std::time::Instant;

fn is_shortcut_press(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press && key.modifiers.is_empty()
}

impl App {
    #[cfg(test)]
    pub(super) fn key(&mut self, key: KeyEvent) -> Option<HostAction> {
        self.key_with_worker(key, None)
    }

    pub(super) fn key_with_worker(
        &mut self,
        key: KeyEvent,
        worker: Option<&Worker>,
    ) -> Option<HostAction> {
        let now = Instant::now();
        self.expire_leader(now);
        if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
            && (key.code != CrosstermKeyCode::Char(',') || !key.modifiers.is_empty())
        {
            self.cancel_older_step();
        }
        if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
            && !matches!(key.code, CrosstermKeyCode::Enter)
        {
            self.cancel_chat_block_intent();
        }
        let owner = self.input_owner();
        // Confirmation needs raw releases to distinguish a held q from two presses.
        if owner == InputOwner::Confirmation {
            self.confirmation_key(key);
            return None;
        }
        let key = input_key(key)?;
        if owner != InputOwner::Panel {
            self.transcript_drag = None;
        }
        if !matches!(owner, InputOwner::Panel | InputOwner::Message) {
            self.sync_editor_agent();
        }
        match owner {
            InputOwner::Panel => {
                self.panel_key(key);
            }
            InputOwner::Message => {
                self.message_key(key, worker);
            }
            InputOwner::DirectorCreate => self.director_create_key(key),
            InputOwner::Remove => {
                self.route_remove_dialog(key);
            }
            InputOwner::ChatPicker => {
                self.route_chat_picker_key(key);
            }
            InputOwner::Picker => self.picker_key(key),
            InputOwner::Help => self.help_key(key),
            InputOwner::Leader | InputOwner::Pane => {
                return self.pane_key(key, worker, now, owner == InputOwner::Leader);
            }
            InputOwner::Confirmation => unreachable!(),
        }
        None
    }

    fn pane_key(
        &mut self,
        key: KeyEvent,
        worker: Option<&Worker>,
        now: Instant,
        leader: bool,
    ) -> Option<HostAction> {
        if !leader && matches!(self.focus, Focus::Board | Focus::Artifacts) {
            if !self.route_global_shortcut(key) {
                match self.focus {
                    Focus::Board => self.board_key(key),
                    Focus::Artifacts => self.artifacts_key(key),
                    _ => unreachable!(),
                }
            }
            return None;
        }
        // Esc cancels the whole visible chord, not the editor underneath it.
        if leader && key.code == CrosstermKeyCode::Esc && is_shortcut_press(key) {
            self.clear_leader();
            return None;
        }
        if self.route_cancel_input_wait(key)
            || self.route_alt_up(key)
            || self.route_interrupt_key(key)
            || self.route_prompt_stash(key)
        {
            return None;
        }

        if leader {
            return self.leader_key(key, now);
        }
        if self.route_global_shortcut(key) {
            return None;
        }

        // Space is reserved at a fresh Normal-mode boundary only. Do not
        // fall back to a leader if an editor in Select mode ignores Space.
        if key.code == CrosstermKeyCode::Char(' ')
            && is_shortcut_press(key)
            && self.global_shortcuts_available()
        {
            self.open_leader(LeaderMenu::Root, now);
            return None;
        }

        let focus = self.focus;
        match focus {
            Focus::Inbox => self.inbox_key(key, worker),
            Focus::Input => self.input_key(key, worker),
            Focus::Board | Focus::Artifacts => unreachable!("read-only pane already handled"),
            _ if self.shared_key(key) => {}
            Focus::Transcript => self.transcript_key(key),
            Focus::Directors | Focus::Projects => self.chat_header_key(key),
        }
        if self.focus != focus {
            self.cancel_chat_intent();
        }
        None
    }

    fn leader_key(&mut self, key: KeyEvent, now: Instant) -> Option<HostAction> {
        let leader = self.leader.as_mut()?;
        if !self.hit_rects.leader.is_empty() && key.modifiers.is_empty() {
            let delta = match key.code {
                CrosstermKeyCode::Up => -1,
                CrosstermKeyCode::Down => 1,
                _ => 0,
            };
            if delta != 0 {
                leader.scroll = leader.scroll.saturating_add_signed(delta);
                self.dirty = true;
                return None;
            }
        }
        let menu = leader.menu;
        if !menu.accepts(key) {
            return None;
        }
        match menu.action(key) {
            Some(LeaderAction::Open(next)) => self.open_leader(next, now),
            action => {
                self.clear_leader();
                if let Some(action) = action {
                    return self.leader_action(action);
                }
                self.notice(Severity::Warning, UNKNOWN_LEADER_KEY);
            }
        }
        None
    }

    pub(super) fn global_shortcuts_available(&self) -> bool {
        match self.focus {
            Focus::Input => self.editor.accepts_global_shortcuts(),
            Focus::Inbox => {
                self.inbox.awaiting_custom_step.is_none()
                    && (!self.inbox_editor_active() || self.inbox.editor.accepts_global_shortcuts())
            }
            _ => true,
        }
    }

    fn route_global_shortcut(&mut self, key: KeyEvent) -> bool {
        if !self.global_shortcuts_available() || !key.modifiers.is_empty() {
            return false;
        }
        // Consume repeats without opening an overlay or falling back to the editor.
        match key.code {
            CrosstermKeyCode::Char('q') => {
                if is_shortcut_press(key) {
                    self.quit_confirmation = Some(Confirmation::new(
                        ConfirmationKind::Quit(self.attach_at_quit()),
                        Some(Instant::now()),
                    ));
                    self.dirty = true;
                }
            }
            CrosstermKeyCode::Char('m') if self.message.available() => {
                if is_shortcut_press(key)
                    && !self.expire_message(Instant::now())
                    && self.message.open()
                {
                    self.copied_until = None;
                    self.dirty = true;
                }
            }
            _ => return false,
        }
        true
    }

    fn attach_at_quit(&self) -> Option<AttachAtQuit> {
        let action = self.action.as_ref()?;
        Some(AttachAtQuit {
            id: action.agent.clone(),
            name: self.agent_name(&action.agent),
            phase: action.attach_phase()?,
        })
    }

    pub(super) fn refresh_confirmation(&mut self) {
        let Some(confirm) = &self.quit_confirmation else {
            return;
        };
        match &confirm.kind {
            ConfirmationKind::Quit(previous) => {
                let current = self.attach_at_quit();
                if *previous != current {
                    let last_q = confirm.last_q;
                    self.quit_confirmation =
                        Some(Confirmation::new(ConfirmationKind::Quit(current), last_q));
                    self.dirty = true;
                }
            }
            ConfirmationKind::Kill {
                id,
                name,
                lifecycle,
            } => {
                if !self.link.connected
                    || self.selected.as_ref() != Some(id)
                    || !self.agents.iter().any(|row| {
                        &row.id == id && &row.name == name && &row.lifecycle == lifecycle
                    })
                {
                    self.quit_confirmation = None;
                    self.dirty = true;
                }
            }
            ConfirmationKind::InterruptTree(job) => {
                if !self.link.connected
                    || self.selected.as_ref() != Some(&job.root)
                    || !self
                        .agents
                        .iter()
                        .any(|row| row.id == job.root && row.name == job.name)
                {
                    self.quit_confirmation = None;
                    self.dirty = true;
                }
            }
        }
    }

    fn confirmation_key(&mut self, key: KeyEvent) {
        self.refresh_confirmation();
        let Some(confirm) = &mut self.quit_confirmation else {
            return;
        };
        if !key.modifiers.is_empty() {
            return;
        }
        if key.kind == KeyEventKind::Press {
            confirm.pressed_accept = false;
            if matches!(
                key.code,
                CrosstermKeyCode::Esc | CrosstermKeyCode::Char('n')
            ) {
                self.cancel_confirmation();
                return;
            }
        }
        let visible = !confirm.accept.is_empty();
        let accept = match (&confirm.kind, key.code, key.kind) {
            (ConfirmationKind::Quit(_), CrosstermKeyCode::Char('q'), KeyEventKind::Release) => {
                confirm.last_q = None;
                false
            }
            (ConfirmationKind::Quit(_), CrosstermKeyCode::Char('q'), kind) => {
                confirm.press_q(Instant::now(), kind == KeyEventKind::Repeat) && visible
            }
            (ConfirmationKind::Kill { .. }, CrosstermKeyCode::Char('y'), KeyEventKind::Press)
            | (ConfirmationKind::InterruptTree(_), CrosstermKeyCode::Enter, KeyEventKind::Press) => {
                visible
            }
            _ => false,
        };
        if accept {
            self.accept_confirmation();
        }
    }

    pub(super) fn accept_confirmation(&mut self) {
        self.refresh_confirmation();
        let mutation_pending = self.mutation_pending();
        if let Some(confirm) = self.quit_confirmation.take_if(|confirm| {
            !confirm.accept.is_empty()
                && (!mutation_pending || matches!(confirm.kind, ConfirmationKind::Quit(_)))
        }) {
            match confirm.kind {
                ConfirmationKind::Quit(_) => self.quit = true,
                ConfirmationKind::Kill { id, name, .. } => {
                    let work = self.stop_work(id, StopMode::Kill);
                    self.queue_lifecycle(work, format!("Killing {name}…"));
                }
                ConfirmationKind::InterruptTree(job) => self.queue_tree(job),
            }
            self.dirty = true;
        }
    }

    pub(super) fn cancel_confirmation(&mut self) {
        if let Some(Confirmation {
            kind: ConfirmationKind::Kill { name, .. },
            ..
        }) = self.quit_confirmation.take()
        {
            self.notice(Severity::Info, format!("Kill {name} cancelled"));
        }
        self.dirty = true;
    }

    fn route_cancel_input_wait(&mut self, key: KeyEvent) -> bool {
        if self.focus != Focus::Input
            || key.code != CrosstermKeyCode::Esc
            || !key.modifiers.is_empty()
        {
            return false;
        }
        let Some(agent) = self
            .editor_agent
            .as_ref()
            .filter(|id| Some(*id) == self.selected.as_ref())
        else {
            return false;
        };
        let revision = self.editor_revision;
        let deferred_slash = self
            .popup
            .deferred_slash
            .take_if(|submission| &submission.id == agent && submission.revision == revision)
            .is_some();
        let pending = self
            .popup
            .pending_picker
            .as_ref()
            .filter(|pending| self.picker_draft_is_current(pending));
        let deferred_submit = pending.is_some_and(|p| matches!(p.intent, PickerIntent::Submit(_)));
        let has_pending = pending.is_some();
        if has_pending {
            self.popup.pending_picker = None;
        }
        if deferred_slash || deferred_submit {
            self.notice(Severity::Info, "Submission cancelled; draft retained");
        } else if has_pending {
            self.notice(Severity::Info, "Picker closed; draft retained");
        } else {
            return false;
        }
        true
    }

    fn route_alt_up(&mut self, key: KeyEvent) -> bool {
        // Pi's alt+up: take the queued messages back into the draft; the
        // running turn continues.
        if key.modifiers == KeyModifiers::ALT
            && key.code == CrosstermKeyCode::Up
            && !matches!(self.focus, Focus::Inbox | Focus::Board)
        {
            match self.selected.clone() {
                // Nothing of the owner's queued: clearing would only requeue the rest.
                Some(id)
                    if !self
                        .agents
                        .iter()
                        .find(|a| a.id == id)
                        .is_some_and(|a| a.queued.iter().any(may_dequeue)) =>
                {
                    self.notice(
                        Severity::Info,
                        format!("Nothing of yours is queued for {}", self.agent_name(&id)),
                    );
                }
                Some(id) => {
                    let status = format!("Taking back {}'s queued messages…", self.agent_name(&id));
                    self.queue_lifecycle(Work::Dequeue(id), status);
                }
                None => self.notice(Severity::Warning, NO_AGENT_SELECTED),
            }
            return true;
        }
        false
    }

    pub(super) fn interrupt_target(&self) -> Option<&AgentId> {
        match self.focus {
            Focus::Board => None,
            Focus::Inbox => self
                .inbox
                .requests
                .get(self.inbox.index)
                .map(|r| &r.agent_id),
            _ => self.selected.as_ref(),
        }
    }

    fn route_interrupt_key(&mut self, key: KeyEvent) -> bool {
        if self.focus != Focus::Board
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == CrosstermKeyCode::Char('c')
        {
            if let Some(id) = self.interrupt_target().cloned() {
                if !self.mutation_pending() {
                    self.interrupt_during_attach = self.action.as_ref().is_some_and(|a| a.attach);
                }
                self.queue(Work::Interrupt(id));
            } else {
                self.notice(Severity::Warning, NO_AGENT_SELECTED);
            }
            return true;
        }
        false
    }

    fn help_key(&mut self, key: KeyEvent) {
        match key.code {
            CrosstermKeyCode::Esc | CrosstermKeyCode::Enter | CrosstermKeyCode::Char('?' | 'q') => {
                self.help = false;
                self.help_scroll = 0;
            }
            // The narrow overlay is one scrolling column.
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                self.help_scroll = self.help_scroll.saturating_add(1);
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => {
                self.help_scroll = self.help_scroll.saturating_sub(1);
            }
            _ => {}
        }
    }

    fn picker_key(&mut self, key: KeyEvent) {
        if self.model_picker_query_key(key) {
            return;
        }
        let Some(picker) = self.popup.picker.as_mut() else {
            return;
        };
        let count = picker.options.len();
        let code = match (picker.kind, key.code) {
            (PickerKind::Thinking, CrosstermKeyCode::Char('k')) => CrosstermKeyCode::Up,
            (PickerKind::Thinking, CrosstermKeyCode::Char('j')) => CrosstermKeyCode::Down,
            (_, code) => code,
        };
        match code {
            CrosstermKeyCode::Esc => {
                self.popup.picker = None;
                self.notice(Severity::Info, "Picker closed; draft retained");
            }
            CrosstermKeyCode::Up => picker.index = picker.index.saturating_sub(1),
            CrosstermKeyCode::Down => {
                picker.index = picker.index.saturating_add(1).min(count.saturating_sub(1));
            }
            CrosstermKeyCode::Enter if count != 0 && key.kind == KeyEventKind::Press => {
                let picker = self.popup.picker.take().expect("picker open");
                let selected = &picker.options[picker.index];
                let agent = self.agent_name(&picker.agent);
                let (model, thinking, status) = match picker.kind {
                    PickerKind::Model => (
                        Some(selected.value.clone()),
                        None,
                        format!("Switching model for {agent} to {}…", selected.name),
                    ),
                    PickerKind::Thinking => (
                        None,
                        Some(selected.value.clone()),
                        format!("Setting {agent} thinking to {}…", selected.name),
                    ),
                };
                self.queue_lifecycle(
                    Work::Configure {
                        id: picker.agent,
                        model,
                        thinking,
                        revision: Some(picker.revision),
                    },
                    status,
                );
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn model_picker_query_key(&mut self, key: KeyEvent) -> bool {
        if !(key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT) {
            return false;
        }
        let Some(picker) = self
            .popup
            .picker
            .as_ref()
            .filter(|p| p.kind == PickerKind::Model)
        else {
            return false;
        };
        let mut query = picker.query.clone();
        match key.code {
            CrosstermKeyCode::Char(ch) => query.push(ch),
            CrosstermKeyCode::Backspace => {
                query.pop();
            }
            _ => return false,
        }
        self.update_model_picker_query(query);
        true
    }

    pub(super) fn update_model_picker_query(&mut self, query: String) {
        let Some(picker) = self.popup.picker.as_mut() else {
            return;
        };
        let draft = format!("/model {query}");
        picker.set_query(query);
        if self.editor.text() != draft {
            self.editor.set_text(&draft);
            self.editor_revision += 1;
        }
        picker.revision = self.editor_revision;
        self.dirty = true;
    }

    pub(super) fn paste_model_picker_query(&mut self, text: &str) {
        let Some(picker) = self
            .popup
            .picker
            .as_ref()
            .filter(|p| p.kind == PickerKind::Model)
        else {
            return;
        };
        let mut query = picker.query.clone();
        let pasted = text.replace("\r\n", " ").replace(['\r', '\n'], " ");
        query.extend(pasted.chars().filter(|ch| !ch.is_control()));
        self.update_model_picker_query(query);
    }

    pub(super) fn shared_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            CrosstermKeyCode::Tab => self.cycle_focus(),
            CrosstermKeyCode::BackTab => self.cycle_thinking(),
            CrosstermKeyCode::Char('?') => self.help = true,
            CrosstermKeyCode::Char('i') => self.focus_input(),
            _ => return false,
        }
        true
    }

    fn open_leader(&mut self, menu: LeaderMenu, now: Instant) {
        self.leader = Some(LeaderState {
            menu,
            deadline: now + LEADER_TIMEOUT,
            scroll: 0,
        });
        self.hit_rects.leader = Default::default();
        self.dirty = true;
    }

    pub(super) fn clear_leader(&mut self) {
        self.leader = None;
        self.hit_rects.leader = Default::default();
        self.dirty = true;
    }

    /// Expire a pending leader prefix. The event loop calls this while idle,
    /// and key handling checks it too so the first post-timeout key is normal.
    pub(super) fn expire_leader(&mut self, now: Instant) -> bool {
        if self.leader.is_some_and(|leader| now >= leader.deadline) {
            self.clear_leader();
            true
        } else {
            false
        }
    }

    pub(super) fn open_director_create(&mut self) {
        if self.mutation_pending() {
            self.notice(
                Severity::Warning,
                "Another action is in progress; try again",
            );
            return;
        }
        self.director_create = Some(DirectorCreateDialog::default());
        self.dismiss_pickers();
        self.dirty = true;
    }

    fn director_create_key(&mut self, key: KeyEvent) {
        let Some(mut dialog) = self.director_create.take() else {
            return;
        };
        match key.code {
            CrosstermKeyCode::Esc => {
                self.notice(Severity::Info, "Director creation cancelled");
            }
            CrosstermKeyCode::Enter if key.kind == KeyEventKind::Press => {
                let name = dialog.name.trim().to_owned();
                if name.is_empty() {
                    dialog.issue = Some((Severity::Error, "A director name is required".into()));
                    self.director_create = Some(dialog);
                } else if self.mutation_pending() {
                    dialog.issue = Some((
                        Severity::Warning,
                        "Another action is in progress; try again".into(),
                    ));
                    self.director_create = Some(dialog);
                } else {
                    self.queue(Work::DirectorCreate {
                        name,
                        repo_keys: dialog.checked.into_iter().collect(),
                    });
                }
            }
            CrosstermKeyCode::Tab | CrosstermKeyCode::BackTab => {
                dialog.repo_focused = !dialog.repo_focused;
                if dialog.repo_focused
                    && (dialog.repo_request.is_none() || matches!(dialog.repos, Some(Err(_))))
                {
                    self.director_repo_generation = self.director_repo_generation.wrapping_add(1);
                    dialog.repo_request = Some(self.director_repo_generation);
                    dialog.repo_due = true;
                    dialog.repos = None;
                }
                self.director_create = Some(dialog);
            }
            code if dialog.repo_focused => {
                if let Some(Ok(repos)) = &dialog.repos {
                    match code {
                        CrosstermKeyCode::Up | CrosstermKeyCode::Char('k') => {
                            dialog.repo_cursor = dialog.repo_cursor.saturating_sub(1)
                        }
                        CrosstermKeyCode::Down | CrosstermKeyCode::Char('j') => {
                            dialog.repo_cursor = dialog
                                .repo_cursor
                                .saturating_add(1)
                                .min(repos.len().saturating_sub(1))
                        }
                        CrosstermKeyCode::Char(' ') if key.modifiers.is_empty() => {
                            if let Some(repo) = repos.get(dialog.repo_cursor)
                                && !dialog.checked.remove(&repo.key)
                            {
                                dialog.checked.insert(repo.key.clone());
                            }
                        }
                        _ => {}
                    }
                }
                self.director_create = Some(dialog);
            }
            CrosstermKeyCode::Backspace => {
                if dialog.name.pop().is_some() {
                    dialog.issue = None;
                }
                self.director_create = Some(dialog);
            }
            CrosstermKeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !ch.is_control() =>
            {
                dialog.name.push(ch);
                dialog.issue = None;
                self.director_create = Some(dialog);
            }
            _ => self.director_create = Some(dialog),
        }
        self.dirty = true;
    }

    fn leader_action(&mut self, action: LeaderAction) -> Option<HostAction> {
        match (action, self.selected.clone()) {
            (
                LeaderAction::Attach
                | LeaderAction::Review
                | LeaderAction::Park
                | LeaderAction::Kill
                | LeaderAction::Resume,
                None,
            ) => {
                self.notice(Severity::Warning, NO_AGENT_SELECTED);
                None
            }
            (LeaderAction::Attach, Some(id)) => Some(HostAction::Attach(id)),
            (LeaderAction::Review, Some(id)) => {
                let workspace = self
                    .agents
                    .iter()
                    .find(|row| {
                        row.id == id
                            && row.workspace_project_lead.as_ref() == Some(&id)
                            && row.workspace_creator.as_ref() == Some(&id)
                    })
                    .and_then(|row| row.workspace_id.clone());
                if let Some(workspace) = workspace {
                    Some(HostAction::Review(id, workspace))
                } else {
                    self.notice(
                        Severity::Warning,
                        "Select the original managed project lead",
                    );
                    None
                }
            }
            (LeaderAction::NewDirector, _) => {
                self.open_director_create();
                None
            }
            (LeaderAction::Directors | LeaderAction::Projects, _) => {
                if self.global_shortcuts_available() {
                    self.open_chat_shortcut(action == LeaderAction::Directors);
                }
                None
            }
            (LeaderAction::Park, Some(id)) => {
                let status = format!("Parking {}…", self.agent_name(&id));
                let work = self.stop_work(id, StopMode::Park);
                self.queue_lifecycle(work, status);
                None
            }
            (LeaderAction::Wake, _) => {
                self.invoke_wake();
                None
            }
            (LeaderAction::Kill, Some(id)) => {
                if !self.link.connected {
                    self.notice(Severity::Warning, "Cannot kill while offline");
                } else if let Some(row) = self.agents.iter().find(|row| row.id == id) {
                    self.quit_confirmation = Some(Confirmation::new(
                        ConfirmationKind::Kill {
                            id,
                            name: row.name.clone(),
                            lifecycle: row.lifecycle.clone(),
                        },
                        None,
                    ));
                    self.dirty = true;
                } else {
                    self.notice(
                        Severity::Warning,
                        "The selected agent is no longer available",
                    );
                }
                None
            }
            (LeaderAction::Delete, _) => {
                self.open_remove();
                None
            }
            (LeaderAction::Resume, Some(id)) => {
                let status = format!("Resuming {}…", self.agent_name(&id));
                self.queue_lifecycle(
                    Work::Resume {
                        ids: vec![id],
                        repair: true,
                    },
                    status,
                );
                None
            }
            (LeaderAction::Artifacts, _) => {
                self.open_artifacts();
                None
            }
            (LeaderAction::Board, _) => {
                self.open_board();
                None
            }
            (LeaderAction::RepoBoards, _) => {
                self.transcript_drag = None;
                self.board.open_repos();
                self.dismiss_pickers();
                self.focus = Focus::Board;
                self.dirty = true;
                None
            }
            (LeaderAction::Issues, _) => {
                if self.global_shortcuts_available() {
                    self.open_issues();
                }
                None
            }
            (LeaderAction::Inbox, _) => {
                if self.focus != Focus::Inbox {
                    self.open_inbox();
                }
                None
            }
            (LeaderAction::Tree(operation), _) => {
                self.invoke_tree(operation);
                None
            }
            (LeaderAction::Open(_), _) => unreachable!("submenu handled before action dispatch"),
        }
    }

    fn board_key(&mut self, key: KeyEvent) {
        match key.code {
            CrosstermKeyCode::Esc => {
                if self.board.back() {
                    if !self.board.is_open() {
                        self.focus = Focus::Transcript;
                    }
                    self.dirty = true;
                }
            }
            CrosstermKeyCode::Up | CrosstermKeyCode::Char('k') => {
                self.board.move_selection(-1);
                self.dirty = true;
            }
            CrosstermKeyCode::Down | CrosstermKeyCode::Char('j') => {
                self.board.move_selection(1);
                self.dirty = true;
            }
            CrosstermKeyCode::PageUp if self.board.is_detail() => {
                self.board.scroll(-(PAGE_ROWS as isize));
                self.dirty = true;
            }
            CrosstermKeyCode::PageDown if self.board.is_detail() => {
                self.board.scroll(PAGE_ROWS as isize);
                self.dirty = true;
            }
            CrosstermKeyCode::Enter => {
                self.board.open_selected();
                self.dirty = true;
            }
            CrosstermKeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.board.refresh();
                self.dirty = true;
            }
            _ => {}
        }
    }

    pub(super) fn open_board(&mut self) {
        let Some(row) = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|row| &row.id == id))
        else {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return;
        };
        self.transcript_drag = None;
        self.board.open(row.id.clone(), row.name.clone());
        self.dismiss_pickers();
        self.focus = Focus::Board;
        self.dirty = true;
    }

    #[cfg(test)]
    pub(super) fn kill_armed(&self) -> bool {
        matches!(
            self.quit_confirmation.as_ref().map(|confirm| &confirm.kind),
            Some(ConfirmationKind::Kill { .. })
        )
    }

    fn stop_work(&self, id: AgentId, mode: StopMode) -> Work {
        let before = self
            .agents
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.lifecycle.clone());
        Work::Stop { id, mode, before }
    }

    fn transcript_key(&mut self, key: KeyEvent) {
        match key.code {
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                self.rearm_project_tail();
                self.transcript.view.scroll = self.transcript.view.scroll.saturating_add(1)
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => self.scroll_up(1),
            CrosstermKeyCode::Char('.') if key.modifiers.is_empty() => {
                self.project_layout_only();
                let height = usize::from(self.hit_rects.transcript_inner.height);
                self.transcript.view.focus_step(true, height);
                self.dirty = true;
            }
            CrosstermKeyCode::Char(',') if is_shortcut_press(key) => self.previous_block(),
            CrosstermKeyCode::Char('v') if is_shortcut_press(key) => self.toggle_chat(),
            CrosstermKeyCode::Enter if is_shortcut_press(key) => self.enter_chat_block(),
            CrosstermKeyCode::Char('i') => self.focus_input(),
            _ => {}
        }
    }

    fn route_prompt_stash(&mut self, key: KeyEvent) -> bool {
        let alt = KeyModifiers::ALT;
        // Legacy Alt+Shift+S and kitty alternate keys can arrive as uppercase
        // S; crossterm drops the explicit Shift bit for kitty's alternate code.
        if !matches!(key.code, CrosstermKeyCode::Char('s' | 'S'))
            || !(key.modifiers == (alt | KeyModifiers::CONTROL)
                || key.modifiers == (alt | KeyModifiers::SHIFT)
                || (key.code == CrosstermKeyCode::Char('S') && key.modifiers == alt))
        {
            return false;
        }
        // The stash shortcut takes precedence over a pending leader and
        // must not reach a pending command in the inbox editor.
        self.clear_leader();
        if self.focus != Focus::Input || key.kind != KeyEventKind::Press {
            return true;
        }
        let Some(id) = self.editor_agent.clone() else {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return true;
        };
        match self.prompt_stashes.entry(id) {
            MapEntry::Occupied(stash) if self.editor.text().is_empty() => {
                self.editor.restore_prompt(stash.remove());
            }
            MapEntry::Occupied(_) => {
                self.notice(
                    Severity::Warning,
                    "Empty the editor to restore the stash; both drafts kept",
                );
                return true;
            }
            MapEntry::Vacant(slot) => {
                let Some(prompt) = self.editor.stash_prompt() else {
                    self.notice(Severity::Info, "Nothing to stash");
                    return true;
                };
                slot.insert(prompt);
            }
        }
        self.editor_revision += 1;
        self.history_pos = None;
        self.reset_popup_choice();
        self.dirty = true;
        true
    }

    pub(super) fn input_key(&mut self, event: KeyEvent, worker: Option<&Worker>) {
        self.popup.path_tab_wait = None;
        if self.route_input_history(event) {
            return;
        }
        let plain = event.modifiers.is_empty() || event.modifiers == KeyModifiers::SHIFT;
        if self.route_at_completion(event, plain)
            || self.route_slash_completion(event, plain)
            || self.route_slash_tab_completion(event)
        {
            return;
        }
        self.input_editor_key(event, worker);
    }

    fn route_input_history(&mut self, event: KeyEvent) -> bool {
        if event.code == CrosstermKeyCode::BackTab {
            self.cycle_thinking();
            return true;
        }
        event.modifiers.is_empty()
            && matches!(event.code, CrosstermKeyCode::Up | CrosstermKeyCode::Down)
            && self.recall_history(event.code == CrosstermKeyCode::Up)
    }

    pub(super) fn path_tab_waiting(&self) -> bool {
        self.popup
            .path_tab_wait
            .as_ref()
            .is_some_and(|(id, revision)| {
                self.selected.as_ref() == Some(id) && self.editor_revision == *revision
            })
    }

    fn route_at_completion(&mut self, event: KeyEvent, plain: bool) -> bool {
        if !plain {
            return false;
        }
        let Some((token, query, state)) = self.at_matches() else {
            return false;
        };
        let matches = match state {
            AtState::Ready(matches) if !matches.is_empty() => matches,
            // Nothing to choose yet: Enter sends the text as typed.
            _ if event.code == CrosstermKeyCode::Tab => {
                self.popup.path_tab_wait = self
                    .selected
                    .clone()
                    .map(|agent| (agent, self.editor_revision));
                self.dirty = true;
                return true;
            }
            _ => Vec::new(),
        };
        let count = matches.len();
        match event.code {
            CrosstermKeyCode::Esc => {
                self.popup.at_dismissed = Some((self.selected.clone(), self.editor_revision));
                true
            }
            CrosstermKeyCode::Up | CrosstermKeyCode::Down if count > 0 => {
                self.step_popup(
                    if event.code == CrosstermKeyCode::Up {
                        -1
                    } else {
                        1
                    },
                    count,
                );
                true
            }
            CrosstermKeyCode::Enter | CrosstermKeyCode::Tab
                if count > 0 && event.modifiers.is_empty() =>
            {
                if event.code != CrosstermKeyCode::Enter || event.kind == KeyEventKind::Press {
                    self.accept_path(token, query, matches);
                }
                true
            }
            _ => false,
        }
    }

    fn route_slash_completion(&mut self, event: KeyEvent, plain: bool) -> bool {
        if !plain {
            return false;
        }
        let Some(count) = self.slash_matches().map(|m| m.len()).filter(|&n| n > 0) else {
            return false;
        };
        match event.code {
            CrosstermKeyCode::Up | CrosstermKeyCode::Down => {
                self.step_popup(
                    if event.code == CrosstermKeyCode::Up {
                        -1
                    } else {
                        1
                    },
                    count,
                );
                true
            }
            // Enter runs the exact, only or chosen command; an ambiguous
            // prefix (or a bare `/`) waits for a choice instead of guessing.
            CrosstermKeyCode::Enter
                if event.modifiers.is_empty()
                    && (event.kind != KeyEventKind::Press || !self.accept_slash_match(false)) =>
            {
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    /// Move the choice in a nonempty popup (a stale index clamps first).
    pub(super) fn step_popup(&mut self, delta: isize, count: usize) {
        let last = count.saturating_sub(1);
        self.popup.slash_index = self
            .popup
            .slash_index
            .min(last)
            .saturating_add_signed(delta)
            .min(last);
        self.popup.slash_chosen = true;
    }

    pub(super) fn reset_popup_choice(&mut self) {
        self.popup.slash_index = 0;
        self.popup.slash_chosen = false;
    }

    fn route_slash_tab_completion(&mut self, event: KeyEvent) -> bool {
        event.code == CrosstermKeyCode::Tab
            && event.modifiers.is_empty()
            && self.complete_slash_command()
    }

    fn input_editor_key(&mut self, event: KeyEvent, worker: Option<&Worker>) {
        let before = self.editor.text();
        let outcome = self.editor.handle_key(event);
        let text = self.editor.text();
        if text != before {
            self.editor_revision += 1;
            self.reset_popup_choice();
            if let Some(id) = self.selected.clone() {
                if text.starts_with('/')
                    && !self.commands.contains_key(&id)
                    && self.command_lane != super::sync::CommandLane::Closed
                {
                    self.commands_due = true;
                }
                // `/model ` or `/thinking `: open the picker as soon as the
                // space is typed; esc keeps the draft for typed arguments.
                if text.strip_suffix(' ') == Some(before.as_str())
                    && self.editor.is_inserting()
                    && let Some(name) = text.strip_prefix('/').and_then(|t| t.strip_suffix(' '))
                    && !name.contains(char::is_whitespace)
                    && let Some(command) = self
                        .commands
                        .get(&id)
                        .and_then(|commands| commands.iter().find(|c| c.name == name))
                        .filter(|c| {
                            matches!(c.action, CommandAction::Model | CommandAction::Thinking)
                        })
                        .cloned()
                {
                    self.run_slash_command(
                        Submission::new(id, text, SendMode::Auto, self.editor_revision),
                        command,
                        "",
                    );
                    return;
                }
            }
        }
        match outcome {
            Outcome::Submit(_) if event.kind != KeyEventKind::Press => {}
            Outcome::Submit(kind) => {
                let Some(id) = self.selected.clone() else {
                    self.notice(Severity::Warning, NO_AGENT_SELECTED);
                    return;
                };
                let mode = match kind {
                    SubmitKind::Default => SendMode::Auto,
                    SubmitKind::FollowUp => SendMode::FollowUp,
                };
                let submission =
                    Submission::new(id, self.editor.text(), mode, self.editor_revision);
                if submission.text.trim().is_empty() {
                    self.notice(Severity::Warning, "Message is empty");
                } else if self.mutation_pending()
                    && let Some(pending) = &mut self.popup.pending_picker
                    && pending.agent == submission.id
                {
                    match pending.intent {
                        PickerIntent::Model
                            if model_query_from_draft(&submission.text).is_some() =>
                        {
                            // Enter before choices are visible cannot select one.
                        }
                        PickerIntent::Model => self.submit_input(submission),
                        _ => pending.intent = PickerIntent::Submit(submission),
                    }
                } else {
                    self.submit_input(submission);
                }
            }
            Outcome::Escape => self.focus = Focus::Transcript,
            Outcome::ExternalEditor => {
                self.edit_externally(ExternalEditorTarget::Input, worker);
            }
            Outcome::Yank(text) => self.yank(text),
            Outcome::Handled => {}
            Outcome::Ignored => {
                self.shared_key(event);
            }
        }
    }

    fn complete_slash_command(&mut self) -> bool {
        let text = self.editor.text();
        let Some(body) = text.strip_prefix('/') else {
            return false;
        };
        if body.chars().any(char::is_whitespace) {
            return false;
        }
        let Some(id) = self.selected.clone() else {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return true;
        };
        let Some(commands) = self.commands.get(&id) else {
            self.commands_due = self.command_lane != super::sync::CommandLane::Closed;
            self.dirty = true;
            return true;
        };
        if !commands
            .iter()
            .any(|command| command.name.starts_with(body))
        {
            self.notice(Severity::Warning, "No matching slash command");
        } else {
            self.accept_slash_match(true);
        }
        self.dirty = true;
        true
    }

    pub(super) fn submit_input(&mut self, submission: Submission) {
        let text = &submission.text;
        let id = &submission.id;
        if text.trim_start().starts_with('!') {
            self.notice(
                Severity::Warning,
                "Pi shell commands are attach-only; use `space o a`",
            );
            self.dirty = true;
            return;
        }
        let slash = if let Some((name, arguments)) = slash_parts(text) {
            let Some(commands) = self.commands.get(id) else {
                if self.command_lane == super::sync::CommandLane::Closed {
                    self.slash_submission_not_attempted("host worker unavailable");
                    return;
                }
                self.popup.deferred_slash = Some(submission);
                self.commands_due = true;
                self.dirty = true;
                return;
            };
            let mut matches = commands.iter().filter(|command| command.name == name);
            let first = matches.next();
            // A reserved native route wins even if a host lists the same
            // name earlier as an ordinary prompt or another command.
            let native = |command: &&AgentCommand| command.action == CommandAction::NativePanel;
            let command = first
                .filter(native)
                .or_else(|| matches.find(native))
                .or(first);
            if command.is_some_and(|command| command.action == CommandAction::NativePanel) {
                if self.composer_owns_input() {
                    self.begin_panel(id.clone(), name, arguments);
                }
                return;
            }
            command.map(|command| (command.clone(), arguments.to_owned()))
        } else {
            None
        };
        let history = self.history.entry(id.clone()).or_default();
        if history.last() != Some(text) {
            history.push(text.clone());
            if history.len() > HISTORY {
                history.remove(0);
            }
        }
        self.history_pos = None;
        if let Some((command, arguments)) = slash {
            self.run_slash_command(submission, command, &arguments);
            return;
        }
        self.queue(Work::Send(submission));
    }

    fn run_slash_command(
        &mut self,
        mut submission: Submission,
        command: AgentCommand,
        arguments: &str,
    ) {
        let name = self.agent_name(&submission.id);
        match command.action {
            CommandAction::NativePanel => self.begin_panel(submission.id, &command.name, arguments),
            CommandAction::Prompt => {
                submission.consume = super::ConsumeDraft::OnAdmission;
                self.queue(Work::Send(submission));
            }
            CommandAction::AttachOnly => {
                self.notice(
                    Severity::Warning,
                    format!(
                        "Pi command `/{}` needs Pi's TUI; attach with `space o a`",
                        command.name
                    ),
                );
                self.dirty = true;
            }
            CommandAction::Compact => {
                let instructions = (!arguments.is_empty()).then(|| arguments.to_owned());
                self.queue_lifecycle(
                    Work::Compact {
                        id: submission.id,
                        instructions,
                        revision: submission.revision,
                    },
                    format!("Compacting {name}…"),
                );
            }
            CommandAction::Model | CommandAction::Thinking => {
                let model = command.action == CommandAction::Model;
                if model || arguments.is_empty() {
                    // An older Enter can still submit a command, but only the
                    // current composer can start another UI-owning picker.
                    if !self.can_show_picker() {
                        return;
                    }
                    let pending = PendingPicker {
                        agent: submission.id,
                        revision: submission.revision,
                        intent: if model {
                            PickerIntent::Model
                        } else {
                            PickerIntent::Thinking
                        },
                    };
                    if self.queue(Work::Models {
                        id: pending.agent.clone(),
                        kind: pending.kind(),
                        revision: Some(pending.revision),
                        cycle: false,
                    }) {
                        self.popup.pending_picker = Some(pending);
                    }
                } else {
                    self.queue_lifecycle(
                        Work::Configure {
                            id: submission.id,
                            model: None,
                            thinking: Some(arguments.to_owned()),
                            revision: Some(submission.revision),
                        },
                        format!("Changing {name}'s thinking level…"),
                    );
                }
            }
            CommandAction::Name => {
                let action = if arguments.is_empty() {
                    AgentControl::GetSessionName
                } else {
                    AgentControl::SetSessionName {
                        name: arguments.to_owned(),
                    }
                };
                self.queue_lifecycle(
                    Work::Control {
                        id: submission.id,
                        action,
                        revision: submission.revision,
                    },
                    format!("Updating {name}'s session name…"),
                );
            }
            CommandAction::Session | CommandAction::Export | CommandAction::Copy => {
                let action = match command.action {
                    CommandAction::Session if arguments.is_empty() => AgentControl::SessionStats,
                    CommandAction::Export => AgentControl::ExportHtml {
                        output_path: (!arguments.is_empty())
                            .then(|| unquote_path(arguments).to_owned()),
                    },
                    CommandAction::Copy if arguments.is_empty() => AgentControl::CopyAssistantText,
                    _ => {
                        self.notice(
                            Severity::Warning,
                            format!("`/{}` takes no arguments", command.name),
                        );
                        self.dirty = true;
                        return;
                    }
                };
                self.queue_lifecycle(
                    Work::Control {
                        id: submission.id,
                        action,
                        revision: submission.revision,
                    },
                    format!("Running /{} for {name}…", command.name),
                );
            }
        }
    }

    /// Tab visits each visible header control independently, then Inbox and Input.
    fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            Focus::Transcript if self.has_directors_control() => Focus::Directors,
            Focus::Transcript | Focus::Directors if self.has_projects_control() => Focus::Projects,
            Focus::Transcript | Focus::Directors | Focus::Projects
                if !self.inbox.requests.is_empty() =>
            {
                self.open_inbox();
                return;
            }
            Focus::Transcript | Focus::Directors | Focus::Projects | Focus::Inbox => Focus::Input,
            Focus::Input | Focus::Board | Focus::Artifacts => Focus::Transcript,
        };
    }

    /// Focus the input ready to type, as `i` promises: an input left in
    /// Normal or Select mode is put back in Insert, as Helix's `i` would.
    fn focus_input(&mut self) {
        self.focus = Focus::Input;
        if !self.editor.is_inserting() {
            self.editor.handle_key(KeyEvent::new(
                CrosstermKeyCode::Char('i'),
                KeyModifiers::NONE,
            ));
        }
    }

    /// Up on an empty input recalls the last message sent to this agent;
    /// while a recalled entry is unedited, Up/Down step through the rest and
    /// Down past the newest clears the input. Otherwise the keys edit.
    fn recall_history(&mut self, older: bool) -> bool {
        if !self.editor.is_inserting() {
            return false;
        }
        let Some(id) = self.selected.clone() else {
            return false;
        };
        let Some(history) = self.history.get(&id).filter(|h| !h.is_empty()) else {
            return false;
        };
        let text = self.editor.text();
        let browsing = self
            .history_pos
            .as_ref()
            .filter(|(agent, pos)| agent == &id && history.get(*pos) == Some(&text))
            .map(|(_, pos)| *pos);
        let next = match (browsing, older) {
            (None, true) if text.is_empty() => Some(history.len() - 1),
            (Some(pos), true) => Some(pos.saturating_sub(1)),
            (Some(pos), false) if pos + 1 < history.len() => Some(pos + 1),
            (Some(_), false) => None,
            (None, _) => return false,
        };
        let recalled = next.map_or_else(String::new, |pos| history[pos].clone());
        self.editor.set_text(&recalled);
        self.editor_revision += 1;
        self.history_pos = next.map(|pos| (id, pos));
        self.dirty = true;
        true
    }

    /// Shift+tab, as in Pi: move the selected agent to its next thinking level.
    fn cycle_thinking(&mut self) {
        let Some(id) = self.selected.clone() else {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return;
        };
        let status = format!("Cycling {}'s thinking level…", self.agent_name(&id));
        self.queue_lifecycle(
            Work::Models {
                id,
                kind: PickerKind::Thinking,
                revision: None,
                cycle: true,
            },
            status,
        );
    }

    pub(super) fn apply_next_thinking(
        &mut self,
        id: AgentId,
        result: Result<ModelsResult, String>,
    ) {
        let models = match result {
            Ok(models) => models,
            Err(error) => {
                self.notice(
                    Severity::Error,
                    format!(
                        "Could not load thinking levels for {}: {error}",
                        self.agent_name(&id)
                    ),
                );
                return;
            }
        };
        let levels = &models.thinking_levels;
        if levels.is_empty() {
            self.notice(Severity::Warning, NO_THINKING_LEVELS);
            return;
        }
        let next = models
            .thinking
            .as_deref()
            .and_then(|current| levels.iter().position(|level| level == current))
            .map_or(0, |index| (index + 1) % levels.len());
        let level = levels[next].clone();
        let status = format!("Setting {} thinking to {level}…", self.agent_name(&id));
        self.queue_lifecycle(
            Work::Configure {
                id,
                model: None,
                thinking: Some(level),
                revision: None,
            },
            status,
        );
    }

    /// The selected agent's commands matching a `/prefix` draft, or `None`
    /// when the draft is not a bare command name or the catalog is unloaded.
    /// An exact name comes first; the rest keep the catalog's order.
    pub(super) fn slash_matches(&self) -> Option<Vec<&AgentCommand>> {
        if self.focus != Focus::Input || !self.editor.is_inserting() {
            return None;
        }
        let text = self.editor.text();
        let body = text.strip_prefix('/')?;
        if body.chars().any(char::is_whitespace) {
            return None;
        }
        let commands = self.commands.get(self.selected.as_ref()?)?;
        let mut matches: Vec<_> = commands
            .iter()
            .filter(|command| command.name.starts_with(body))
            .collect();
        matches.sort_by_key(|command| command.name != body);
        Some(matches)
    }

    /// Complete a `/prefix` draft: to an exact name, a single match or the
    /// owner's chosen row; when several match and none was chosen, `extend`
    /// (Tab) completes their shared prefix. False when nothing was decided.
    fn accept_slash_match(&mut self, extend: bool) -> bool {
        let Some(matches) = self
            .slash_matches()
            .filter(|m| !m.is_empty())
            .map(|m| m.iter().map(|c| c.name.clone()).collect::<Vec<_>>())
        else {
            return false;
        };
        let body = self.editor.text()[1..].to_owned();
        let index = self.popup.slash_index.min(matches.len() - 1);
        let name = if matches[0] == body && !self.popup.slash_chosen {
            matches[0].clone()
        } else if matches.len() == 1 || self.popup.slash_chosen {
            matches[index].clone()
        } else {
            let mut prefix = matches[0].clone();
            for name in &matches[1..] {
                let shared = prefix
                    .char_indices()
                    .zip(name.chars())
                    .find(|((_, a), b)| a != b)
                    .map_or(prefix.len().min(name.len()), |((i, _), _)| i);
                prefix.truncate(shared);
            }
            if !extend || prefix.len() <= body.len() {
                // The suggestion list already shows how to choose.
                return false;
            }
            prefix
        };
        if !extend
            && let Some(id) = self.selected.clone()
            && self.commands.get(&id).is_some_and(|cs| {
                cs.iter()
                    .any(|c| c.name == name && c.action == CommandAction::NativePanel)
            })
        {
            self.begin_panel(id, &name, "");
            return false;
        }
        let completed = format!("/{name}");
        if self.editor.text() != completed {
            self.editor.set_text(&completed);
            self.editor_revision += 1;
        }
        self.reset_popup_choice();
        true
    }

    /// The `@` query at the cursor while the popup may show: Insert mode in
    /// the input, not a slash command, and not closed with Esc since.
    pub(super) fn at_query(&self) -> Option<(AtToken, Query)> {
        if self.focus != Focus::Input
            || !self.editor.is_inserting()
            || self.popup.at_dismissed.as_ref()
                == Some(&(self.selected.clone(), self.editor_revision))
        {
            return None;
        }
        let selected = self.selected.as_ref()?;
        let agent = self.agents.iter().find(|a| &a.id == selected)?;
        // The director's tools resolve relative paths against its empty
        // private cwd, so it completes from the launch directory and gets
        // `~/` or absolute paths.
        let launch = self
            .popup
            .launch_dir
            .as_deref()
            .filter(|_| agent.role == Role::Director);
        let cwd = launch.unwrap_or(&agent.cwd);
        let text = self.editor.text();
        if is_slash_command_prefix(&text) {
            return None;
        }
        // A recalled message is resent as it was until the owner edits it.
        if let Some((agent, pos)) = &self.history_pos
            && agent == selected
            && self.history.get(agent).and_then(|h| h.get(*pos)) == Some(&text)
        {
            return None;
        }
        let token = files::at_token(&text, self.editor.cursor_offset())?;
        let mut query = files::parse_query(&token.query, cwd, self.popup.home.as_deref());
        if let Some(launch) = launch {
            query.anchor(launch, self.popup.home.as_deref());
        }
        Some((token, query))
    }

    /// Start the listing the open `@` popup needs and collect finished ones;
    /// a closed popup drops them all, so a stale result is never shown.
    pub(super) fn refresh_listings(&mut self) {
        let Some((_, query)) = self.at_query() else {
            self.popup.listings.clear();
            self.popup.at_ranked = None;
            return;
        };
        let source = query.source;
        self.popup
            .listings
            .entry(source.clone())
            .or_insert_with(|| match spawn_listing(source) {
                Ok(listing) => Listing::Loading(listing),
                Err(error) => Listing::Failed(error),
            });
        for listing in self.popup.listings.values_mut() {
            if let Listing::Loading(rx) = listing {
                *listing = match rx.try_recv() {
                    Ok(Ok(entries)) => Listing::Ready(entries),
                    Ok(Err(error)) => Listing::Failed(error),
                    Err(TryRecvError::Empty) => continue,
                    Err(TryRecvError::Disconnected) => Listing::Failed("listing stopped".into()),
                };
                self.dirty = true;
            }
        }
    }

    /// The open `@` popup: its token, query and ranked matches.
    pub(super) fn at_matches(&mut self) -> Option<(AtToken, Query, AtState)> {
        let (token, query) = self.at_query()?;
        let state = match self.popup.listings.get(&query.source) {
            None | Some(Listing::Loading(_)) => AtState::Loading,
            Some(Listing::Failed(error)) => AtState::Failed(error.clone()),
            Some(Listing::Ready(entries)) => match &self.popup.at_ranked {
                Some((ranked_for, ranked)) if ranked_for == &query => {
                    AtState::Ready(ranked.clone())
                }
                _ => {
                    let ranked = query.matches(entries);
                    self.popup.at_ranked = Some((query.clone(), ranked.clone()));
                    AtState::Ready(ranked)
                }
            },
        };
        Some((token, query, state))
    }

    /// Insert the highlighted path; a bare `@` (or `@dir/`) with several
    /// candidates waits for a choice instead of guessing.
    fn accept_path(&mut self, token: AtToken, query: Query, matches: Vec<Entry>) {
        if matches.len() > 1 && !self.popup.slash_chosen && query.needle.is_empty() {
            // A bare @ with several paths needs a choice from the visible list.
            return;
        }
        let entry = &matches[self.popup.slash_index.min(matches.len() - 1)];
        let (text, cursor) = files::insertion(&format!("{}{}", query.base, query.prefix), entry);
        // Whitespace already after the token: consume it rather than
        // doubling it, and step past the inserted space as usual.
        let end = token.end
            + usize::from(
                text.ends_with(' ')
                    && self
                        .editor
                        .text()
                        .chars()
                        .nth(token.end)
                        .is_some_and(|c| c == ' '),
            );
        self.editor.replace(token.start, end, &text, cursor);
        self.editor_revision += 1;
        self.reset_popup_choice();
    }
}
