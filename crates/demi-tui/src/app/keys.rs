use super::desk::DraftScope;
use super::help::{LeaderAction, LeaderMenu, LeaderState, help_key_press};
use super::host::HostAction;
use super::message::Severity;
use super::text::{ComposerText, classify_input, unquote_path};
use super::{
    App, AtState, DirectorCreateDialog, ExternalEditorTarget, Focus, HISTORY, InputOwner, Listing,
    NO_AGENT_SELECTED, NO_THINKING_LEVELS, PAGE_ROWS, PendingPicker, PickerIntent, PickerKind,
    PickerTarget, Submission, is_slash_command_prefix, may_dequeue,
};
use crate::editor::{Outcome, SubmitKind};
use crate::files;
use crate::files::{AtToken, Entry, Query};
use crate::terminal::input_key;
use crate::worker::{Work, spawn_listing};
use crossterm::event::KeyCode as CrosstermKeyCode;
use crossterm::event::{KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::agent::{Lifecycle, Role};
use demi_protocol::control::{AgentCommand, AgentControl, CommandAction, ModelsResult};
use demi_protocol::daemon::SendMode;
use demi_protocol::ids::AgentId;
use std::sync::mpsc::TryRecvError;
use std::time::Instant;

#[derive(PartialEq, Eq)]
pub(super) struct StashTarget {
    scope: DraftScope,
    revision: u64,
    visit: u64,
}

pub(super) fn is_prompt_stash_key(key: KeyEvent) -> bool {
    let alt = KeyModifiers::ALT;
    // Legacy Alt+Shift+S and kitty alternate key reports.
    matches!(key.code, CrosstermKeyCode::Char('s' | 'S'))
        && (key.modifiers == (alt | KeyModifiers::CONTROL)
            || key.modifiers == (alt | KeyModifiers::SHIFT)
            || (key.code == CrosstermKeyCode::Char('S') && key.modifiers == alt))
}

fn is_shortcut_press(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press && key.modifiers.is_empty()
}

impl App {
    // Termius can send only Repeat for a tap. Promote the first report
    // before routing; let motion repeat, but don't re-arm one-shot actions
    // on a redraw, focus change or receipt. Without releases we need quiet
    // since the *last* report, not since the start of a hold.
    fn normalize_arrow(&mut self, mut key: KeyEvent, now: Instant) -> KeyEvent {
        use CrosstermKeyCode::{Down, Left, Right, Up};
        if !matches!(key.code, Up | Down | Left | Right) {
            return key;
        }
        self.arrow_bursts.retain(|(first, last)| {
            now.saturating_duration_since(*last) < super::inbox::LEGACY_REVIEW_QUIET
                && (first.code != key.code || key.kind == KeyEventKind::Repeat)
        });
        if key.kind == KeyEventKind::Release {
            return key;
        }
        // A real Press owns that arrow even if the modifiers change during
        // a hold. With only Repeat reports, Left and Alt+Left are distinct.
        if let Some((_, last)) = self.arrow_bursts.iter_mut().find(|(first, _)| {
            first.code == key.code
                && (first.kind == KeyEventKind::Press || first.modifiers == key.modifiers)
        }) {
            *last = now;
        } else {
            self.arrow_bursts.push((key, now));
            key.kind = KeyEventKind::Press;
        }
        key
    }

    // Track the physical Enter independently of artifact confirmations. Alt
    // or Meta may come up before Enter; legacy repeats can look like presses
    // of a different shortcut. Never change the event routed to the editor.
    fn transfer_holds_enter(&mut self, key: KeyEvent, owner: InputOwner, now: Instant) -> bool {
        let last = self.attachments.fenced_enter.take();
        if key.kind == KeyEventKind::Release {
            return false;
        }

        let chat = owner == InputOwner::Pane && self.focus == Focus::Input;
        let project = self.project_prompt_root().is_some();
        let newline = key.modifiers.contains(KeyModifiers::SHIFT)
            && !key.modifiers.contains(KeyModifiers::ALT)
            && ((chat && self.editor.is_inserting())
                || (project
                    && self
                        .project_draft_editor()
                        .is_some_and(|(e, _)| e.is_inserting())));
        let held = last.is_some_and(|at| {
            key.kind == KeyEventKind::Repeat
                || now.saturating_duration_since(at) < super::inbox::LEGACY_REVIEW_QUIET
        });
        let transfer = (chat || project)
            && (self.import_pending()
                || self.paste_pending()
                || (project && self.project_has_files())
                || (chat && !self.current_attachment_refs().is_empty()));
        if held || self.paste_refusal.is_some() || (transfer && !newline) {
            self.attachments.fenced_enter = Some(now);
        }
        held && !newline
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Option<HostAction> {
        use CrosstermKeyCode::{Enter, Esc, Modifier};
        let now = Instant::now();
        let owner = self.input_owner();
        // Even when a refusal or completion consumes the event, observe
        // each Enter report: a swallowed repeat isn't a quiet interval.
        let transfer_held = key.code == Enter && self.transfer_holds_enter(key, owner, now);
        if self.paste_refusal.is_some() {
            if is_shortcut_press(key) && key.code == CrosstermKeyCode::Esc {
                self.paste_refusal = None;
                self.dirty = true;
            }
            return None;
        }
        let original_kind = key.kind;
        let key = self.normalize_arrow(key, now);
        let held_enter = self.artifacts.enter_held(key, now);
        if transfer_held {
            return None;
        }
        // Esc may be the first byte of a delayed reply. Let it cancel
        // normally, but only a deliberate new key breaks the burst.
        if key.kind == KeyEventKind::Press && !matches!(key.code, Enter | Esc | Modifier(_)) {
            self.attachments.fenced_enter = None;
        }
        // A completion can consume Esc without leaving Insert.
        if is_shortcut_press(key)
            && key.code == CrosstermKeyCode::Esc
            && ((owner == InputOwner::Pane && self.focus == Focus::Input)
                || (owner == InputOwner::Desk && self.project_prompt_root().is_some()))
        {
            if self.import_pending() {
                self.release_imports();
            }
            if self.paste_pending() {
                self.cancel_copies("Paste canceled");
            }
        }
        if held_enter && self.artifacts.fence_enter_after_artifact_action {
            // A byte-only terminal can repeat Enter as a fresh-looking press.
            // Never let the tail of an artifact action copy the next link or reach chat.
            return None;
        }
        if key.kind == KeyEventKind::Press {
            self.cancel_project_prompt_pointer();
            if let Some(picker) = &mut self.popup.picker {
                picker.project_press = None;
            }
        }
        if self.review_suffix_down == Some(key.code) && key.kind == KeyEventKind::Repeat {
            // A completed chord or review can expose the composer or Desk
            // before the terminal finishes reporting a held suffix.
            return None;
        }
        if is_shortcut_press(key) && self.review_letter(owner) == Some(key.code) {
            self.review_suffix_down = Some(key.code);
        } else if self.review_suffix_down == Some(key.code)
            && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Release)
        {
            self.review_suffix_down = None;
        }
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
        if key.code == CrosstermKeyCode::Char('s') && key.modifiers.is_empty() {
            if self.stash_suffix_down && key.kind == KeyEventKind::Repeat {
                // The menu closed on the press. Don't turn its trailing
                // repeats into the Normal-mode regex selector.
                return None;
            }
            self.stash_suffix_down = is_shortcut_press(key)
                && owner == InputOwner::Leader
                && self
                    .leader
                    .as_ref()
                    .is_some_and(|l| l.menu == LeaderMenu::Chat);
        } else if key.kind == KeyEventKind::Press {
            self.stash_suffix_down = false;
        }
        if key.kind == KeyEventKind::Release {
            self.message.key_released(key);
            self.desk_ack_key_released(key);
            if key.code == CrosstermKeyCode::Enter {
                self.inbox_enter_released();
            }
        }
        if owner == InputOwner::Confirmation {
            if self.fresh.review_open() {
                self.fresh_key(key, Instant::now());
            } else if self.outbox.review_open() {
                self.outbox_key(key);
            } else if self.artifact_review_open() && held_enter {
                // Do not forward a repeat or an Enter still held from the chooser.
                if let Some(confirm) = &mut self.quit_confirmation {
                    confirm.held_enter_hint = true;
                    self.dirty = true;
                }
            } else {
                self.confirmation_key(key);
            }
            return None;
        }
        let key = input_key(key)?;
        let review_enter = key.kind == KeyEventKind::Press && key.code == CrosstermKeyCode::Enter;
        let before_request = review_enter
            .then(|| self.inbox_detail_id().cloned())
            .flatten();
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
                self.message_key(key, Instant::now());
            }
            InputOwner::Direct => {
                self.handle_direct_key(key);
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
            InputOwner::Desk => {
                if self.try_open_leader(key) || self.try_open_context_help(key) {
                    self.interrupt_desk_update_controls();
                } else {
                    self.handle_project_key(key);
                }
            }
            InputOwner::Leader => return self.leader_key(key),
            InputOwner::Pane => self.pane_key(key, original_kind != key.kind, held_enter),
            InputOwner::Confirmation => unreachable!(),
        }
        if review_enter
            && self
                .inbox_detail_id()
                .is_some_and(|id| Some(id) != before_request.as_ref())
        {
            self.inbox_review_enter(Instant::now());
        }
        None
    }

    pub(super) fn review_letter(&self, owner: InputOwner) -> Option<CrosstermKeyCode> {
        let accept = match owner {
            InputOwner::Confirmation if !self.outbox.review_open() => {
                self.quit_confirmation.as_ref()?.kind.accept_action()
            }
            _ => return None,
        };
        match accept {
            super::operations::ReviewAccept::Letter(ch, _) => Some(CrosstermKeyCode::Char(ch)),
            super::operations::ReviewAccept::Enter(_) => None,
        }
    }

    fn pane_key(&mut self, key: KeyEvent, inferred_arrow: bool, held_enter: bool) {
        if self.artifact_revision_composing() {
            self.artifacts_key(key, held_enter);
            return;
        }
        if self.try_open_leader(key) {
            return;
        }
        if self.try_open_context_help(key) {
            return;
        }
        if !matches!(self.focus, Focus::Artifacts | Focus::Board | Focus::Inbox)
            && (self.active_topic_key(key) || self.topic_read_only())
        {
            return;
        }
        let focus = self.focus;
        if !matches!(focus, Focus::Board | Focus::Artifacts)
            && (self.route_cancel_input_wait(key)
                || self.route_alt_up(key)
                || self.route_interrupt_key(key)
                || self.route_prompt_stash(key))
        {
            return;
        }
        match focus {
            Focus::Inbox => self.inbox_key(key, inferred_arrow),
            Focus::Input => self.input_key(key),
            Focus::Board => self.board_key(key),
            Focus::Artifacts => self.artifacts_key(key, held_enter),
            _ if self.shared_key(key) => {}
            Focus::Transcript => {
                if !self.handle_direct_context_key(key) {
                    self.transcript_key(key);
                }
            }
            Focus::Directors | Focus::Projects => self.chat_header_key(key),
        }
        if self.focus != focus {
            self.cancel_chat_intent();
        }
    }

    pub(super) fn try_open_context_help(&mut self, key: KeyEvent) -> bool {
        if help_key_press(key) && self.global_shortcuts_available() {
            self.help = true;
            self.dirty = true;
            return true;
        }
        false
    }

    /// Space starts a chord at a fresh Normal boundary only. The owning
    /// pane, form, picker or editor gets all other Space events unchanged.
    pub(super) fn try_open_leader(&mut self, key: KeyEvent) -> bool {
        if key.code != CrosstermKeyCode::Char(' ')
            || !key.modifiers.is_empty()
            || !self.global_shortcuts_available()
        {
            return false;
        }
        if key.kind == KeyEventKind::Press {
            self.open_leader(LeaderMenu::Root);
        }
        true
    }

    fn leader_key(&mut self, key: KeyEvent) -> Option<HostAction> {
        use CrosstermKeyCode as K;
        let menu = self.leader.as_ref()?.menu;
        let action = menu
            .bindings()
            .iter()
            .find(|binding| is_shortcut_press(key) && key.code == K::Char(binding.key))
            .map(|binding| binding.action);
        if action.is_some_and(|a| {
            a.is_lifecycle_suffix()
                || matches!(
                    a,
                    LeaderAction::ToggleHandler | LeaderAction::RenameOverview
                )
        }) || (self.project_prompt_page()
            && matches!(
                action,
                Some(
                    LeaderAction::Model
                        | LeaderAction::Thinking
                        | LeaderAction::Repository
                        | LeaderAction::Mcp
                )
            ))
        {
            // Suppress explicit repeat events even when registry drift cancels
            // the chord and leaves another input owner underneath.
            self.review_suffix_down = Some(key.code);
        }
        if key.code == K::Esc && is_shortcut_press(key) {
            self.cancel_leader();
            return None;
        }
        if key.kind == KeyEventKind::Press {
            // Check push data before the action, not only what happened to
            // be on screen when Space was pressed. Never re-route this key
            // to a new target, another modal, or the editor if scope drifted.
            if !self.drain_feed()
                || self
                    .leader
                    .as_ref()
                    .is_some_and(|leader| leader.anchor != self.leader_anchor())
                || self.input_owner() != InputOwner::Leader
            {
                self.cancel_leader();
                self.notice(Severity::Warning, "Context changed; command cancelled");
                return None;
            }
            if help_key_press(key) {
                self.help = true;
                self.dirty = true;
                return None;
            }
        }
        let leader = self.leader.as_mut()?;
        if !self.hit_rects.leader.is_empty() && key.modifiers.is_empty() {
            let delta = match key.code {
                K::Up => -1,
                K::Down => 1,
                _ => 0,
            };
            if delta != 0 {
                leader.scroll = leader.scroll.saturating_add_signed(delta);
                leader.quiet_painted = false;
                self.dirty = true;
                return None;
            }
        }
        if key.kind != KeyEventKind::Press {
            return None;
        }
        if key.code == K::Backspace && key.modifiers.is_empty() {
            if menu == LeaderMenu::Project {
                self.key_leave_project_command_target();
                let anchor = self.leader_anchor();
                if let Some(leader) = &mut self.leader {
                    leader.anchor = anchor;
                }
            }
            if menu != LeaderMenu::Root {
                self.open_leader(LeaderMenu::Root);
            }
            return None;
        }
        if let Some(action) = action.filter(|&a| self.leader_action_visible(a)) {
            if action == LeaderAction::ToggleHandler {
                let leader = self.leader.as_ref()?;
                if !leader.quiet_painted {
                    self.leader_hint("Show the project and command before pressing h".into());
                    return None;
                }
                let scope = leader.anchor.toggle_scope()?.clone();
                self.cancel_leader();
                self.begin_project_toggle(scope);
                return None;
            }
            let session_plan = self.session_plan(action);
            if let Some(plan) = &session_plan
                && !self
                    .leader
                    .as_ref()?
                    .session_plans
                    .iter()
                    .any(|(a, before)| *a == action && before == plan)
            {
                self.cancel_leader();
                self.notice(
                    Severity::Warning,
                    "Session scope or state changed; command cancelled",
                );
                return None;
            }
            if self.leader_action_available(action) {
                if let Some(plan) = session_plan {
                    self.clear_leader();
                    self.invoke_session_plan(plan);
                    return None;
                }
                match action {
                    LeaderAction::Open(LeaderMenu::Project) => {
                        if self.key_project_target().is_some() {
                            self.finish_project_command_target();
                        } else {
                            self.clear_leader();
                            self.key_open_project_target();
                        }
                    }
                    LeaderAction::Open(next) => self.open_leader(next),
                    LeaderAction::Stash => {
                        let target = self
                            .leader
                            .as_mut()
                            .and_then(|leader| leader.stash_target.take());
                        self.clear_leader();
                        self.toggle_stash_key(target);
                    }
                    LeaderAction::Notice => {
                        let notice = self.leader.as_mut().and_then(|leader| leader.notice.take());
                        self.clear_leader();
                        if let Some(notice) = notice {
                            self.message.open_notice_snapshot(notice);
                            self.copied_until = None;
                        }
                    }
                    _ => {
                        self.clear_leader();
                        // Project commands consume the explicit chooser scope
                        // only AFTER the destination captured its exact lead.
                        let result = self.leader_action(action);
                        if menu == LeaderMenu::Project {
                            self.key_leave_project_command_target();
                        }
                        if self.review_letter(self.input_owner()) == Some(key.code)
                            || (action == LeaderAction::StartProject && self.project_prompt_page())
                        {
                            self.review_suffix_down = Some(key.code);
                        }
                        return result;
                    }
                }
                return None;
            }
            self.leader_hint("Command unavailable here".into());
        } else {
            let bad = match key.code {
                K::Char(ch) if !ch.is_control() => format!("{ch}"),
                other => format!("{other}"),
            };
            self.leader_hint(format!("No command for {} {bad}", menu.prefix()));
        }
        None
    }

    fn leader_hint(&mut self, hint: String) {
        if let Some(leader) = &mut self.leader {
            leader.hint = Some(hint);
            leader.scroll = 0;
            self.dirty = true;
        }
    }

    pub(super) fn global_shortcuts_available(&self) -> bool {
        if self.project_prompt_page() {
            return self.project_prompt_shortcuts();
        }
        if self.key_desk_is_open() {
            return !self.key_desk_topic_entry_active();
        }
        match self.focus {
            Focus::Input => self.editor.accepts_global_shortcuts(),
            Focus::Inbox => {
                self.inbox.awaiting_custom_step.is_none()
                    && !self.key_inbox_uses_space()
                    && !self.inbox_editor_active()
            }
            _ => true,
        }
    }

    fn route_cancel_input_wait(&mut self, key: KeyEvent) -> bool {
        if key.code != CrosstermKeyCode::Esc || !key.modifiers.is_empty() {
            return false;
        }
        if let Some(pending) = &self.popup.pending_picker {
            if key.kind != KeyEventKind::Press {
                return true;
            }
            self.review_suffix_down = Some(key.code);
            if matches!(pending.intent, PickerIntent::LeaderModel(_)) {
                self.popup.pending_picker = None;
                self.notice(Severity::Info, "Picker closed; draft retained");
                return true;
            }
        }
        if self.focus != Focus::Input {
            return false;
        }
        let deferred_slash = self
            .popup
            .deferred_slash
            .as_ref()
            .is_some_and(|draft| self.command_draft_current(draft));
        if deferred_slash {
            self.popup.deferred_slash = None;
        }
        let pending = self
            .popup
            .pending_picker
            .as_ref()
            .filter(|pending| self.picker_draft_is_current(pending));
        let has_pending = pending.is_some();
        if has_pending {
            self.popup.pending_picker = None;
        }
        if deferred_slash {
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
            // Consume the burst tail even after a receipt or target change:
            // it isn't another take-back and must not reach the editor.
            if key.kind != KeyEventKind::Press {
                return true;
            }
            if self.topic_id().is_some() {
                self.notice(Severity::Info, "Review the director’s queue in General");
                return true;
            }
            if let Some(id) = self.selected.clone()
                && self.route_recover_held(&id)
            {
                return true;
            }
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
            Focus::Inbox => self.key_inbox_request().map(|r| &r.agent_id),
            _ if self.topic_read_only() => None,
            _ => self.selected.as_ref(),
        }
    }

    pub(super) fn queue_interrupt(&mut self, id: AgentId, conversation_generation: u32) -> bool {
        if !self.mutation_pending() {
            self.interrupt_during_attach = self.action.as_ref().is_some_and(|a| a.attach);
        }
        self.queue(Work::Interrupt {
            id,
            conversation_generation,
        })
    }

    fn route_interrupt_key(&mut self, key: KeyEvent) -> bool {
        if self.focus != Focus::Board
            && key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == CrosstermKeyCode::Char('c')
        {
            if let Some(id) = self.interrupt_target().cloned() {
                let generation = self.conversation_generation(&id);
                self.queue_interrupt(id, generation);
            } else {
                self.notice(Severity::Warning, NO_AGENT_SELECTED);
            }
            return true;
        }
        false
    }

    fn help_key(&mut self, key: KeyEvent) {
        match key.code {
            CrosstermKeyCode::Esc | CrosstermKeyCode::Char('?')
                if key.kind == KeyEventKind::Press =>
            {
                self.help = false;
                self.help_scroll = 0;
                if key.code == CrosstermKeyCode::Esc {
                    self.cancel_leader();
                }
            }
            CrosstermKeyCode::Char(' ') if is_shortcut_press(key) => {
                self.help = false;
                self.help_scroll = 0;
                if self.leader.is_none() {
                    self.try_open_leader(key);
                }
            }
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                self.help_scroll = self.help_scroll.saturating_add(1);
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => {
                self.help_scroll = self.help_scroll.saturating_sub(1);
            }
            _ => {}
        }
    }

    pub(super) fn picker_key(&mut self, key: KeyEvent) {
        if self.cancel_drifted_leader_model()
            || self.picker_query_key(key)
            || !key.modifiers.is_empty()
        {
            return;
        }
        let Some(picker) = self.popup.picker.as_mut() else {
            return;
        };
        let count = picker.options.len();
        match key.code {
            CrosstermKeyCode::Esc if key.kind == KeyEventKind::Press => {
                self.review_suffix_down = Some(key.code);
                self.popup.picker = None;
                self.notice(Severity::Info, "Picker closed; draft retained");
            }
            CrosstermKeyCode::Up => picker.index = picker.index.saturating_sub(1),
            CrosstermKeyCode::Down => {
                picker.index = picker.index.saturating_add(1).min(count.saturating_sub(1));
            }
            CrosstermKeyCode::Enter if count != 0 && key.kind == KeyEventKind::Press => {
                if matches!(picker.target, PickerTarget::NewProject { .. })
                    && (self.hit_rects.picker.is_empty()
                        || self.hit_rects.project_picker_choice != Some(picker.index))
                {
                    return;
                }
                self.review_suffix_down = Some(key.code);
                let picker = self.popup.picker.take().expect("picker open");
                let selected = &picker.options[picker.index];
                let (id, revision) = match picker.target {
                    PickerTarget::NewProject {
                        root,
                        visit,
                        revision,
                        slash,
                        ..
                    } => {
                        self.choose_project_launch_option(
                            &root,
                            visit,
                            revision,
                            slash,
                            picker.kind,
                            &selected.value,
                        );
                        return;
                    }
                    PickerTarget::Chat {
                        agent,
                        revision,
                        leader_scope,
                    } => (agent, leader_scope.is_none().then_some(revision)),
                };
                let agent = self.agent_name(&id);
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
                        conversation_generation: self.conversation_generation(&id),
                        id,
                        model,
                        thinking,
                        revision,
                    },
                    status,
                );
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn picker_query_key(&mut self, key: KeyEvent) -> bool {
        if !KeyModifiers::SHIFT.contains(key.modifiers) {
            return false;
        }
        match key.code {
            CrosstermKeyCode::Char(ch) if !ch.is_control() => {
                self.edit_picker_query(|query| query.push(ch))
            }
            CrosstermKeyCode::Backspace => self.edit_picker_query(|query| {
                query.pop();
            }),
            _ => false,
        }
    }

    pub(super) fn paste_picker_query(&mut self, text: &str) -> bool {
        self.cancel_drifted_leader_model()
            || self.edit_picker_query(|query| {
                let pasted = text.replace("\r\n", " ").replace(['\r', '\n'], " ");
                query.extend(pasted.chars().filter(|ch| !ch.is_control()));
            })
    }

    fn edit_picker_query(&mut self, edit: impl FnOnce(&mut String)) -> bool {
        let Some(picker) = self.popup.picker.as_mut() else {
            if let Some(PendingPicker {
                intent: PickerIntent::Bare(_, query),
                ..
            }) = &mut self.popup.pending_picker
            {
                edit(query);
                return true;
            }
            return false;
        };
        let mut query = picker.query.clone();
        edit(&mut query);
        // An index or press from the old result list cannot identify a new row.
        self.hit_rects.picker = Default::default();
        self.hit_rects.picker_rows = None;
        self.hit_rects.project_picker_choice = None;
        picker.project_press = None;
        picker.set_query(query);
        // Only /model takes a search as its argument. A /thinking argument
        // is a direct command: never turn a transient filter into one on Esc.
        if picker.kind == PickerKind::Model
            && let PickerTarget::Chat {
                leader_scope: None,
                revision,
                ..
            } = &mut picker.target
        {
            let draft = format!("/model {}", picker.query);
            if self.editor.text() != draft {
                self.editor.set_text(&draft);
                self.editor_revision += 1;
            }
            *revision = self.editor_revision;
        }
        self.dirty = true;
        true
    }

    pub(super) fn shared_key(&mut self, key: KeyEvent) -> bool {
        use CrosstermKeyCode as K;
        match (key.code, key.modifiers) {
            (K::Tab, KeyModifiers::NONE) => self.cycle_focus(false),
            (K::BackTab, KeyModifiers::NONE | KeyModifiers::SHIFT)
            | (K::Tab, KeyModifiers::SHIFT) => self.cycle_focus(true),
            (K::Char('i'), KeyModifiers::NONE) => self.focus_input(),
            _ => return false,
        }
        true
    }

    fn open_leader(&mut self, menu: LeaderMenu) {
        let (anchor, stash_target, notice) = self.leader.take().map_or_else(
            || {
                let notice = self.message.notice_snapshot(Instant::now());
                (self.leader_anchor(), self.stash_key_target(), notice)
            },
            |leader| (leader.anchor, leader.stash_target, leader.notice),
        );
        let session_plans = menu
            .bindings()
            .iter()
            .filter_map(|binding| {
                let action = binding.action;
                self.session_plan(action).map(|plan| (action, plan))
            })
            .collect();
        self.leader = Some(LeaderState {
            menu,
            anchor,
            stash_target,
            quiet_painted: false,
            session_plans,
            notice,
            scroll: 0,
            hint: None,
        });
        self.hit_rects.leader = Default::default();
        self.cancel_chat_intent();
        self.dirty = true;
    }

    pub(super) fn finish_project_command_target(&mut self) {
        if self.key_project_target().is_some() || self.desk_general_command_target().is_some() {
            self.open_leader(LeaderMenu::Project);
        }
    }

    fn cancel_leader(&mut self) {
        if self
            .leader
            .as_ref()
            .is_some_and(|leader| leader.menu == LeaderMenu::Project)
        {
            self.key_leave_project_command_target();
        }
        self.clear_leader();
    }

    pub(super) fn clear_leader(&mut self) {
        if self.leader.take().is_some() {
            self.hit_rects.leader = Default::default();
            self.dirty = true;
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

    pub(super) fn has_addressed_chat(&self) -> bool {
        matches!(
            self.focus,
            Focus::Transcript | Focus::Input | Focus::Directors | Focus::Projects
        ) && self
            .selected
            .as_ref()
            .is_some_and(|id| self.agents.iter().any(|row| &row.id == id))
            && !self.panels.active()
            && !self.key_desk_is_open()
            && !self.topic_read_only()
    }

    pub(super) fn leader_action_visible(&self, action: LeaderAction) -> bool {
        use LeaderAction as A;
        if action == A::Repository {
            return self.project_repository_controls_available();
        }
        // An agent hidden behind a read-only reader or Inbox is not an
        // actionable recipient, even if its ID is still stored in `selected`.
        if matches!(self.focus, Focus::Board | Focus::Artifacts | Focus::Inbox) {
            return matches!(
                action,
                A::Desk
                    | A::Directors
                    | A::Inbox
                    | A::Updates
                    | A::Issues
                    | A::Quit
                    | A::Open(LeaderMenu::Boards | LeaderMenu::Chat)
                    | A::RepoBoards
                    | A::Notice
            );
        }
        if self.project_prompt_page() {
            return matches!(
                action,
                A::Quit
                    | A::Issues
                    | A::Open(LeaderMenu::Chat)
                    | A::Stash
                    | A::Notice
                    | A::Model
                    | A::Thinking
                    | A::Repository
                    | A::Mcp
            );
        }
        if self.key_desk_is_open() && matches!(action, A::Open(LeaderMenu::Agent) | A::Agent(_)) {
            return self.desk_resume_target().is_some()
                && matches!(
                    action,
                    A::Open(LeaderMenu::Agent) | A::Agent(super::help::AgentAction::Resume)
                );
        }
        // A read-only discussion can sit behind a different project's
        // Overview. Route the visible page's commands to its own exact lead.
        if self.topic_read_only()
            && !(self.project_overview()
                && (action == A::Open(LeaderMenu::Project)
                    || LeaderMenu::Project
                        .bindings()
                        .iter()
                        .any(|b| b.action == action)))
        {
            return matches!(
                action,
                A::Desk
                    | A::Directors
                    | A::Updates
                    | A::Inbox
                    | A::Issues
                    | A::Quit
                    | A::Open(LeaderMenu::Chat)
                    | A::Notice
                    | A::Latest
            );
        }
        if self
            .leader
            .as_ref()
            .is_some_and(|leader| leader.menu == LeaderMenu::Project)
            && self.desk_general_command_target().is_some()
            && LeaderMenu::Project
                .bindings()
                .iter()
                .any(|binding| binding.action == action)
        {
            return action == A::Artifacts;
        }
        match action {
            A::ToggleActivity => self.topic_id().is_none() && !self.key_desk_is_open(),
            A::StartProject => self.can_start_project_from_general(),
            A::ToggleHandler => self.project_direct_scope().is_some(),
            A::CheckHandler => self.key_project_status_label().is_some(),
            A::RenameOverview => self.overview_rename_target().is_some(),
            A::Open(LeaderMenu::Agent | LeaderMenu::Tree) if self.key_desk_is_open() => false,
            _ => true,
        }
    }

    pub(super) fn leader_action_available(&self, action: LeaderAction) -> bool {
        use LeaderAction as A;
        let addressed = self.has_addressed_chat();
        let current = self.link.connected
            && !self.link.snapshot_inflight
            && (!self.authoritative_snapshot_received || self.link.state == super::Link::Up);
        match action {
            A::Open(LeaderMenu::Agent) if self.key_desk_is_open() => {
                self.desk_resume_target().is_some()
            }
            A::Open(LeaderMenu::Agent | LeaderMenu::Tree) | A::Latest => addressed,
            A::Board => self.key_board_target().is_some(),
            A::Open(LeaderMenu::Project) => {
                self.key_project_target().is_some()
                    || self.desk_general_command_target().is_some()
                    || self.has_projects_control()
            }
            A::Directors | A::Issues | A::Quit | A::RepoBoards | A::Open(_) => true,
            A::Inbox => self.focus != Focus::Inbox,
            A::Notice => self
                .leader
                .as_ref()
                .is_some_and(|leader| leader.notice.is_some()),
            A::ToggleActivity => self.chat_presentation_available(),
            A::StartProject => self.can_start_project_from_general(),
            A::Identity => addressed && self.key_integrated_action_available(action),
            A::Model | A::Thinking if self.project_prompt_page() => {
                self.project_launch_controls_available()
            }
            A::Repository if self.project_repository_controls_available() => true,
            A::Model | A::Thinking => addressed && current && !self.mutation_pending(),
            A::Mcp if self.project_prompt_page() => self.project_mcp_controls_available(),
            A::Mcp => {
                addressed && current && self.key_chat_controls_visible() && self.key_mcp_available()
            }
            A::Stash => self.stash_key_target().is_some(),
            A::ToggleHandler => self
                .project_direct_scope()
                .is_some_and(|s| current && self.toggle_supported(s.before.handler)),
            A::RenameOverview => self.overview_rename_target().is_some(),
            A::Desk | A::Updates | A::LookAtLead | A::NewTopic | A::CheckHandler | A::Workspace => {
                self.key_integrated_action_available(action)
            }
            A::Artifacts | A::Review => self.key_project_reader_available(action),
            A::Agent(super::help::AgentAction::Resume) if self.key_desk_is_open() => {
                current
                    && self
                        .agent_plan(super::operations::AgentOperation::Resume, false)
                        .is_ok()
            }
            A::Agent(operation) => {
                addressed && current && self.key_agent_action_available(operation)
            }
            A::Tree(_) => addressed && current,
            A::Repository => false,
        }
    }

    fn leader_action(&mut self, action: LeaderAction) -> Option<HostAction> {
        use LeaderAction as A;
        match action {
            A::Directors => self.open_director_picker(),
            A::Inbox => {
                if self.focus != Focus::Inbox {
                    self.open_inbox();
                }
            }
            A::Issues => self.open_issues(),
            A::ToggleActivity => self.toggle_chat(),
            A::StartProject => self.open_project_prompt(),
            A::Quit => self.request_quit(),
            A::Latest => {
                if !self.jump_topic_to_latest() {
                    self.project_layout_only();
                    self.transcript.view.align_heading = false;
                    self.transcript.view.focused = None;
                    self.transcript.view.scroll = self.transcript.previous_max;
                    self.dirty = true;
                }
            }
            A::Model | A::Thinking if self.project_prompt_page() => {
                let kind = if action == A::Model {
                    PickerKind::Model
                } else {
                    PickerKind::Thinking
                };
                self.open_project_launch_picker(kind, false, "");
            }
            A::Repository if self.project_prompt_page() => self.open_project_repository_field(),
            A::Model => self.open_leader_model_picker(),
            A::Thinking => self.cycle_thinking(),
            A::Mcp if self.project_prompt_page() => self.open_project_mcp(false),
            A::Mcp => self.key_open_mcp(),
            A::Board => self.key_open_agent_board(),
            A::RepoBoards => self.key_open_repo_boards(),
            A::Artifacts | A::Review => return self.key_project_reader(action),
            A::Agent(super::help::AgentAction::Delete) => self.open_remove(),
            A::Agent(_) | A::Tree(_) => unreachable!("handled by the session plan"),
            A::RenameOverview => self.open_overview_rename(),
            A::Desk
            | A::Updates
            | A::Identity
            | A::LookAtLead
            | A::NewTopic
            | A::CheckHandler
            | A::Workspace => {
                self.key_integrated_action(action);
            }
            A::Open(_) | A::Notice | A::Stash | A::ToggleHandler => {
                unreachable!("handled with the leader state")
            }
            A::Repository => unreachable!("handled only in the new-project prompt"),
        }
        None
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

    fn transcript_key(&mut self, key: KeyEvent) {
        match key.code {
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                self.scroll_down(1);
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => self.scroll_up(1),
            CrosstermKeyCode::Char('.') if key.modifiers.is_empty() => {
                self.project_layout_only();
                let height = usize::from(self.hit_rects.transcript_inner.height);
                self.transcript.view.focus_step(true, height);
                self.dirty = true;
            }
            CrosstermKeyCode::Char(',') if is_shortcut_press(key) => self.previous_block(),
            CrosstermKeyCode::Enter if is_shortcut_press(key) => self.enter_chat_block(),
            CrosstermKeyCode::Char('i') => self.focus_input(),
            _ => {}
        }
    }

    fn stash_key_target(&self) -> Option<StashTarget> {
        if let Some((root, visit)) = self.project_prompt_stash_scope() {
            return Some(StashTarget {
                scope: DraftScope::NewProject(root),
                revision: 0,
                visit,
            });
        }
        if self.topic_read_only()
            || !self.has_addressed_chat()
            || !self.key_chat_controls_visible()
            || self.editor_agent != self.selected
        {
            return None;
        }
        Some(StashTarget {
            scope: self.current_prompt_scope()?,
            revision: self.editor_revision,
            visit: self.chat.visit,
        })
    }

    fn toggle_stash_key(&mut self, target: Option<StashTarget>) {
        if target.is_none() || target != self.stash_key_target() {
            self.notice(Severity::Warning, "Draft context changed; stash cancelled");
        } else if self.input_owner() == InputOwner::Desk && self.project_prompt_page() {
            self.stash_project_prompt();
        } else if self.input_owner() == InputOwner::Pane {
            self.stash_current_prompt();
        }
    }

    fn route_prompt_stash(&mut self, key: KeyEvent) -> bool {
        if !is_prompt_stash_key(key) {
            return false;
        }
        // Modifier alias for the immediate operation from the composer;
        // frontmost modals (including a leader prefix) own their keys first.
        if self.focus == Focus::Input && key.kind == KeyEventKind::Press {
            let target = self.stash_key_target();
            let anchor = self.leader_anchor();
            if self.drain_feed() && self.leader_anchor() == anchor {
                self.toggle_stash_key(target);
            } else {
                self.notice(Severity::Warning, "Draft context changed; stash cancelled");
            }
        }
        true
    }

    pub(super) fn input_key(&mut self, event: KeyEvent) {
        if self.popup.pending_picker.is_some() && self.picker_query_key(event) {
            return;
        }
        if event.code == CrosstermKeyCode::Char('d') && event.modifiers == KeyModifiers::ALT {
            if event.kind == KeyEventKind::Press {
                self.remove_last_attachment();
            }
            return;
        }
        if event.kind == KeyEventKind::Press
            && event.code == CrosstermKeyCode::Enter
            && !event.modifiers.contains(KeyModifiers::SHIFT)
            && classify_input(&self.editor.text()) == ComposerText::Text
            && self.inspect_unconfirmed_chat()
        {
            return;
        }
        if (matches!(self.live_composer_address(), Some(DraftScope::Chat(_)))
            && self.route_input_history(event))
            || self.route_composer_completion(event)
        {
            return;
        }
        if !matches!(
            event.code,
            CrosstermKeyCode::Tab | CrosstermKeyCode::BackTab
        ) || !self.shared_key(event)
        {
            self.input_editor_key(event);
        }
    }

    fn route_input_history(&mut self, event: KeyEvent) -> bool {
        event.modifiers.is_empty()
            && matches!(event.code, CrosstermKeyCode::Up | CrosstermKeyCode::Down)
            && self.recall_history(event.code == CrosstermKeyCode::Up)
    }

    pub(super) fn path_tab_waiting(&self) -> bool {
        self.popup
            .path_tab_wait
            .as_ref()
            .is_some_and(|(id, revision)| {
                let (current, rev) = self.completion_revision();
                current.as_ref() == Some(id) && rev == *revision
            })
    }

    pub(super) fn route_composer_completion(&mut self, event: KeyEvent) -> bool {
        self.popup.path_tab_wait = None;
        let plain = event.modifiers.is_empty() || event.modifiers == KeyModifiers::SHIFT;
        self.route_at_completion(event, plain)
            || self.route_slash_completion(event, plain)
            || self.route_slash_tab_completion(event)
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
            AtState::Loading
                if self.project_prompt_root().is_some()
                    && event.code == CrosstermKeyCode::Enter
                    && event.modifiers.is_empty() =>
            {
                self.dirty = true;
                return true;
            }
            // Nothing to choose from on a finished listing: Enter sends as typed.
            _ if event.code == CrosstermKeyCode::Tab && event.modifiers.is_empty() => {
                let (scope, revision) = self.completion_revision();
                self.popup.path_tab_wait = scope.map(|scope| (scope, revision));
                self.dirty = true;
                return true;
            }
            _ => Vec::new(),
        };
        let count = matches.len();
        match event.code {
            CrosstermKeyCode::Esc => {
                self.popup.at_dismissed = Some(self.completion_revision());
                if self.project_prompt_root().is_some() {
                    self.reset_popup_choice();
                }
                self.dirty = true;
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
                if (event.code != CrosstermKeyCode::Enter || event.kind == KeyEventKind::Press)
                    && (self.project_prompt_root().is_none()
                        || self.project_completion_is_painted())
                {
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
                    && (event.kind != KeyEventKind::Press
                        || !self.accept_slash_match(false)
                        || self.project_prompt_root().is_some()) =>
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
        if self.project_prompt_root().is_some() {
            self.hit_rects.slash_popup = None;
            self.hit_rects.project_completion_choice = None;
        }
    }

    fn project_completion_is_painted(&self) -> bool {
        self.hit_rects.slash_popup.is_some()
            && self.hit_rects.project_completion_choice == Some(self.popup.slash_index)
    }

    fn route_slash_tab_completion(&mut self, event: KeyEvent) -> bool {
        event.code == CrosstermKeyCode::Tab
            && event.modifiers.is_empty()
            && self.complete_slash_command()
    }

    /// One editor/key path. Only the addressed draft and its admission differ.
    pub(super) fn input_editor_key(&mut self, event: KeyEvent) {
        let project =
            self.project_draft_editor().is_some() && !self.project_repository_field_active();
        let edit = |editor: &mut crate::editor::Editor| editor.handle_key(event);
        let outcome = if project {
            self.project_draft_key(edit)
        } else {
            let before = self.editor.text();
            let outcome = edit(&mut self.editor);
            let text = self.editor.text();
            if text != before {
                self.editor_revision += 1;
                self.reset_popup_choice();
                if let Some(scope) = self.live_composer_address()
                    && let Some(id) = scope.writer()
                {
                    if text.starts_with('/') && !self.commands.contains_key(id) {
                        self.request_catalog();
                    }
                    // Opening a model/thinking picker on space is the same
                    // command route as Enter, not an implicit prompt.
                    if text.strip_suffix(' ') == Some(before.as_str())
                        && self.editor.is_inserting()
                        && let ComposerText::Slash(name, "") = classify_input(&text)
                        && self.catalog_command(id, name).is_some_and(|c| {
                            matches!(c.action, CommandAction::Model | CommandAction::Thinking)
                        })
                    {
                        self.submit_composer_text(SendMode::Auto);
                        return;
                    }
                }
            }
            outcome
        };
        match outcome {
            Outcome::Submit(kind) if event.kind == KeyEventKind::Press => {
                if project {
                    if kind == SubmitKind::Default && event.modifiers.is_empty() {
                        self.submit_project_prompt();
                    } else if kind == SubmitKind::FollowUp {
                        self.notice(Severity::Info, "Use Enter to start this project");
                    }
                } else {
                    self.submit_composer_text(match kind {
                        SubmitKind::Default => SendMode::Auto,
                        SubmitKind::FollowUp => SendMode::FollowUp,
                    });
                }
            }
            Outcome::Escape if project => self.desk_back(),
            Outcome::Escape => self.focus = Focus::Transcript,
            Outcome::ExternalEditor if project => self.edit_unsent_project_externally(),
            Outcome::ExternalEditor => self.edit_externally(ExternalEditorTarget::Input),
            Outcome::Yank(text) => self.yank(text),
            Outcome::Ignored if !project => {
                self.shared_key(event);
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn submit_composer_text(&mut self, mode: SendMode) {
        if self.import_pending() {
            self.show_import_send_blocked();
            return;
        }
        if self.paste_pending() {
            self.notice(Severity::Warning, "Not sent · paste was in progress");
            return;
        }
        let Some(scope) = self.live_composer_address() else {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return;
        };
        let Some(id) = scope.writer().cloned() else {
            return;
        };
        let mut submission = Submission::new(id, self.editor.text(), mode, self.editor_revision);
        submission.command_scope = Some(scope);
        if submission.text.trim().is_empty() && self.current_attachment_refs().is_empty() {
            self.notice(Severity::Warning, "Message is empty");
        } else if self.mutation_pending()
            && let Some(pending) = &self.popup.pending_picker
            && pending.agent == submission.id
            && !matches!(pending.intent, PickerIntent::LeaderModel(_))
            && self.picker_draft_is_current(pending)
        {
            // An Enter before choices arrive is never a deferred selection.
            if pending.kind() == PickerKind::Thinking {
                self.notice(
                    Severity::Info,
                    "Reading thinking levels · press Enter again after loading; draft kept",
                );
            }
        } else {
            self.submit_input(submission);
        }
    }

    fn complete_slash_command(&mut self) -> bool {
        if self.project_prompt_root().is_some() {
            return self.accept_slash_match(true);
        }
        let text = self.editor.text();
        let Some(body) = text.strip_prefix('/') else {
            return false;
        };
        if body.chars().any(char::is_whitespace) {
            return false;
        }
        if self.live_composer_address().is_none() {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return true;
        }
        let Some(matches) = self.slash_matches() else {
            self.request_catalog();
            self.dirty = true;
            return true;
        };
        if matches.is_empty() {
            self.notice(Severity::Warning, "No matching slash command");
        } else {
            self.accept_slash_match(true);
        }
        self.dirty = true;
        true
    }

    pub(super) fn command_draft_current(&self, draft: &Submission) -> bool {
        let expected = draft
            .command_scope
            .clone()
            .unwrap_or_else(|| DraftScope::Chat(draft.id.clone()));
        self.current_prompt_scope().as_ref() == Some(&expected)
            && self.live_composer_address().as_ref() == Some(&expected)
            && self.editor_revision == draft.revision
            && self.editor.text() == draft.text
    }

    fn catalog_command(&self, id: &AgentId, name: &str) -> Option<&AgentCommand> {
        // A reserved native invocation wins even if another command collides.
        let mut commands = self
            .commands
            .get(id)?
            .iter()
            .filter(|command| command.name == name);
        let first = commands.next()?;
        if first.action == CommandAction::NativePanel {
            Some(first)
        } else {
            commands
                .find(|command| command.action == CommandAction::NativePanel)
                .or(Some(first))
        }
    }

    pub(super) fn submit_input(&mut self, mut submission: Submission) {
        if submission.command_scope.is_some() && !self.command_draft_current(&submission) {
            return;
        }
        let topic = matches!(submission.command_scope, Some(DraftScope::Topic(..)));
        let input = classify_input(&submission.text);
        if matches!(input, ComposerText::Slash("new", _)) {
            // Reserved even with files. Only the local General confirmation
            // can rotate the session; the command is never sent to Pi.
            self.open_fresh_review(&submission);
            return;
        }
        if !topic && self.block_attachment_check(&submission.id) {
            return;
        }
        if !topic && self.has_attachment_refs(&submission.id) {
            if let Err(reason) = self.prepare_attachment_send(&mut submission) {
                self.send_failure_notice(&submission.id, Severity::Warning, reason);
                return;
            }
            // Do not classify attachment text into any slash/command route,
            // or add its bare text to the generic history recall list.
            self.queue(Work::Send(submission));
            return;
        }
        if input == ComposerText::Shell {
            self.notice(
                Severity::Warning,
                format!(
                    "Pi shell commands are attach-only.{}",
                    self.attach_command_hint()
                ),
            );
            return;
        }
        if let ComposerText::Slash(name, arguments) = input {
            if name == "mcp" {
                if self.composer_owns_input() {
                    if arguments.is_empty() {
                        self.open_mcp_manager();
                    } else {
                        self.notice(Severity::Warning, "/mcp takes no arguments; draft kept");
                    }
                }
                return;
            }
            if !self.commands.contains_key(&submission.id) {
                if !self.request_catalog() {
                    self.slash_submission_not_attempted("host worker unavailable");
                    return;
                }
                // Native controls remain available under either handler.
                // If this turns out to be an ordinary prompt, however, a
                // pending catalog read cannot make a blocked Send valid.
                if !topic {
                    match self.direct_send_admission(&submission.id) {
                        Ok(fence) => {
                            submission.authority = fence;
                            submission.authority_checked = true;
                        }
                        Err(reason) => submission.command_send_block = Some(reason),
                    }
                }
                self.popup.deferred_slash = Some(submission);
                self.dirty = true;
                return;
            }
            let command = self.catalog_command(&submission.id, name).cloned();
            if let Some(command) = command.filter(|command| command.action != CommandAction::Prompt)
            {
                let args = arguments.to_owned();
                if topic && !self.topic_command_writer_live(&submission.id) {
                    return;
                }
                if !topic && command.action != CommandAction::NativePanel {
                    self.remember_input(&submission);
                }
                self.run_slash_command(submission, command, &args);
                return;
            }
            if topic {
                let message = if name.contains('/')
                    && !name.starts_with("skill:")
                    && self.catalog_command(&submission.id, name).is_none()
                {
                    "A leading slash is not topic text · use @path or put the path in a sentence; draft kept".into()
                } else {
                    format!(
                        "/{} cannot be attributed to this topic on {} · draft kept; nothing sent",
                        super::board::safe_inline(name),
                        self.agent_name(&submission.id)
                    )
                };
                self.notice(Severity::Warning, message);
                return;
            }
            submission.catalogued_prompt = self.catalog_command(&submission.id, name).is_some();
        }
        if topic {
            self.submit_topic_text(submission);
            return;
        }
        if self.block_unconfirmed_submission(&submission) {
            return;
        }
        if let Some(reason) = submission.command_send_block {
            self.notice(Severity::Warning, reason);
            return;
        }
        let Some(current) = self.direct_send_fence(&submission.id) else {
            return;
        };
        if submission.authority_checked && submission.authority != current {
            self.notice(Severity::Warning, "Project authority changed; draft kept");
            return;
        }
        submission.authority = current;
        submission.authority_checked = true;
        self.remember_input(&submission);
        self.queue(Work::Send(submission));
    }

    fn remember_input(&mut self, submission: &Submission) {
        let history = self.history.entry(submission.id.clone()).or_default();
        if history.last() != Some(&submission.text) {
            history.push(submission.text.clone());
            if history.len() > HISTORY {
                history.remove(0);
            }
        }
        self.history_pos = None;
    }

    fn topic_command_writer_live(&mut self, id: &AgentId) -> bool {
        if self
            .agents
            .iter()
            .any(|row| &row.id == id && row.lifecycle == Lifecycle::Running)
        {
            true
        } else {
            self.notice(
                Severity::Warning,
                format!(
                    "{} has no live writer · command not attempted; draft kept",
                    self.agent_name(id)
                ),
            );
            false
        }
    }

    fn run_slash_command(
        &mut self,
        submission: Submission,
        command: AgentCommand,
        arguments: &str,
    ) {
        let name = self.agent_name(&submission.id);
        match command.action {
            CommandAction::NativePanel => {
                if self.composer_owns_input() {
                    self.begin_panel(submission.id, &command.name, arguments);
                }
            }
            CommandAction::Prompt => unreachable!("a catalog prompt needs Send admission"),
            CommandAction::AttachOnly => {
                self.notice(
                    Severity::Warning,
                    format!(
                        "Pi command `/{}` needs Pi's TUI.{}",
                        command.name,
                        self.attach_command_hint()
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
                    let kind = if model {
                        PickerKind::Model
                    } else {
                        PickerKind::Thinking
                    };
                    let pending = PendingPicker {
                        agent: submission.id,
                        revision: submission.revision,
                        intent: if submission.text.trim_start().contains(char::is_whitespace) {
                            PickerIntent::Slash(kind)
                        } else {
                            PickerIntent::Bare(kind, String::new())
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
                            conversation_generation: self.conversation_generation(&submission.id),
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
                        conversation_generation: Some(self.conversation_generation(&submission.id)),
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
                        conversation_generation: Some(self.conversation_generation(&submission.id)),
                        id: submission.id,
                        action,
                        revision: submission.revision,
                    },
                    format!("Running /{} for {name}…", command.name),
                );
            }
        }
    }

    /// Both directions use the same list; hidden controls are skipped.
    fn cycle_focus(&mut self, backwards: bool) {
        if matches!(self.focus, Focus::Board | Focus::Artifacts) {
            return;
        }
        let ring = [
            (Focus::Transcript, true),
            (Focus::Directors, self.has_directors_control()),
            (Focus::Projects, self.has_projects_control()),
            (Focus::Inbox, !self.inbox.requests.is_empty()),
            (Focus::Input, true),
        ];
        let i = ring
            .iter()
            .position(|&(focus, _)| focus == self.focus)
            .unwrap_or(0);
        for step in 1..ring.len() {
            let index = (i + if backwards { ring.len() - step } else { step }) % ring.len();
            let (focus, available) = ring[index];
            if available {
                if focus == Focus::Inbox {
                    self.open_inbox();
                } else {
                    self.focus = focus;
                }
                self.dirty = true;
                return;
            }
        }
    }

    /// Focus the input ready to type, as `i` promises: an input left in
    /// Normal or Select mode is put back in Insert, as Helix's `i` would.
    pub(super) fn focus_input(&mut self) {
        if self.topic_read_only() {
            return;
        }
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
        if !self.editor.is_inserting() || !self.current_attachment_refs().is_empty() {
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

    pub(super) fn can_show_leader_model(&self) -> bool {
        self.has_addressed_chat()
            && self.global_shortcuts_available()
            && self.input_owner() == InputOwner::Pane
            && self.action.is_none()
    }

    fn open_leader_model_picker(&mut self) {
        if !self.can_show_leader_model() {
            return;
        }
        let Some(agent) = self.selected.clone() else {
            return;
        };
        let pending = PendingPicker {
            agent: agent.clone(),
            revision: self.editor_revision,
            intent: PickerIntent::LeaderModel(Box::new(self.leader_anchor())),
        };
        if self.queue(Work::Models {
            id: agent,
            kind: PickerKind::Model,
            revision: Some(pending.revision),
            cycle: false,
        }) {
            self.popup.pending_picker = Some(pending);
        }
    }

    /// Do not apply a model from a search opened for a changed scope. This
    /// press continues to belong to the picker, not the composer underneath.
    fn cancel_drifted_leader_model(&mut self) -> bool {
        if self.popup.picker.as_ref().is_none_or(|p| {
            !matches!(
                p.target,
                PickerTarget::Chat {
                    leader_scope: Some(_),
                    ..
                }
            )
        }) {
            return false;
        }
        if self.drain_feed()
            && self.popup.picker.as_ref().is_some_and(|p| {
                matches!(&p.target, PickerTarget::Chat { leader_scope: Some(scope), revision, .. }
                    if self.leader_anchor() == **scope && self.editor_revision == *revision)
            })
        {
            return false;
        }
        self.popup.picker = None;
        self.notice(
            Severity::Warning,
            "Context changed; picker closed and draft retained",
        );
        true
    }

    /// Space c t: move the addressed agent to its next thinking level.
    fn cycle_thinking(&mut self) {
        let Some(id) = self.selected.clone() else {
            self.notice(Severity::Warning, NO_AGENT_SELECTED);
            return;
        };
        let scope = self.leader_anchor();
        if self.queue(Work::Models {
            id: id.clone(),
            kind: PickerKind::Thinking,
            revision: None,
            cycle: true,
        }) {
            self.popup.pending_thinking_cycle = Some((id, scope));
        }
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
                conversation_generation: self.conversation_generation(&id),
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
        if self.project_repository_field_active() {
            return None;
        }
        let editor = self.completion_editor()?;
        if !editor.is_inserting() {
            return None;
        }
        let text = editor.text();
        let body = text.strip_prefix('/')?;
        if body.chars().any(char::is_whitespace) {
            return None;
        }
        let commands = if self.project_prompt_root().is_some() {
            self.project_draft_commands()
        } else {
            let scope = self.live_composer_address()?;
            let id = scope.writer()?;
            let local = self.fresh_offered(id);
            let remote = self.commands.get(id);
            if !local && remote.is_none() {
                return None;
            }
            let mut matches: Vec<_> = remote
                .into_iter()
                .flatten()
                .filter(|c| c.name != "new" && c.name.starts_with(body))
                .collect();
            if local && "new".starts_with(body) {
                matches.insert(0, &*super::fresh::COMMAND);
            } else if remote.is_none() {
                return None;
            }
            matches.sort_by_key(|command| command.name != body);
            return Some(matches);
        };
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
        let body = self
            .completion_editor()
            .expect("matches have editor")
            .text()[1..]
            .to_owned();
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
        if self.project_prompt_root().is_some() {
            // Local slash resolution never falls through to the live editor.
            let painted = self.project_completion_is_painted();
            // A fully typed exact local command can act or explain refusal
            // immediately. Only an inferred suggestion needs popup paint.
            if !extend && (painted || name == body) {
                self.run_project_slash(&format!("/{name}"));
            } else if painted && name != body {
                self.project_draft_edit(|editor| {
                    editor.replace(1, body.chars().count() + 1, &name, name.chars().count())
                });
            }
            return true;
        }
        if !extend
            && name != "new"
            && name != "mcp"
            && let Some(scope) = self.live_composer_address()
            && let Some(id) = scope.writer()
            && self
                .catalog_command(id, &name)
                .is_some_and(|c| c.action == CommandAction::NativePanel)
        {
            if !matches!(scope, DraftScope::Topic(..)) || self.topic_command_writer_live(id) {
                self.begin_panel(id.clone(), &name, "");
            }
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

    fn completion_editor(&self) -> Option<&crate::editor::Editor> {
        if self.project_prompt_page() {
            return self
                .project_repository_field_editor()
                .or_else(|| self.project_draft_editor())
                .map(|(editor, _)| editor);
        }
        (self.focus == Focus::Input).then_some(&self.editor)
    }

    fn completion_revision(&self) -> (Option<DraftScope>, u64) {
        if let Some((_, revision)) = self
            .project_repository_field_editor()
            .or_else(|| self.project_draft_editor())
        {
            (
                self.project_prompt_root()
                    .cloned()
                    .map(DraftScope::NewProject),
                revision,
            )
        } else {
            (self.live_composer_address(), self.editor_revision)
        }
    }

    /// The `@` query at the cursor while the popup may show: Insert mode in
    /// the input, not a slash command, and not closed with Esc since.
    pub(super) fn at_query(&self) -> Option<(AtToken, Query)> {
        let editor = self.completion_editor()?;
        if !editor.is_inserting()
            || self.popup.at_dismissed.as_ref() == Some(&self.completion_revision())
        {
            return None;
        }
        if self.project_prompt_root().is_some() {
            if !matches!(self.input_owner(), InputOwner::Desk) {
                return None;
            }
            let cwd = self.popup.launch_dir.as_deref()?;
            let text = editor.text();
            if !self.project_repository_field_active()
                && super::desk::project_draft_slash(&text).is_some()
            {
                return None;
            }
            let token = if self.project_repository_field_active() {
                files::leading_at_token(&text, editor.cursor_offset())?
            } else {
                files::at_token(&text, editor.cursor_offset())?
            };
            let mut query = files::parse_query(&token.query, cwd, self.popup.home.as_deref());
            if query
                .prefix
                .strip_prefix("~/")
                .is_some_and(|rest| rest.starts_with('/'))
            {
                return None;
            }
            if let Some(prefix) = query.prefix.strip_prefix("~/") {
                let home = self.popup.home.as_deref()?.to_str()?;
                query.prefix = format!("{}/{prefix}", home.trim_end_matches('/'));
            }
            cwd.to_str()?;
            query.anchor(cwd, None);
            return Some((token, query));
        }
        let scope = self.live_composer_address()?;
        let selected = scope.writer()?;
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
            && matches!(scope, DraftScope::Chat(_))
            && agent == selected
            && self.history.get(agent).and_then(|h| h.get(*pos)) == Some(&text)
        {
            return None;
        }
        let token = files::at_token(&text, self.editor.cursor_offset())?;
        let mut query = files::parse_query(&token.query, cwd, self.popup.home.as_deref());
        if query
            .prefix
            .strip_prefix("~/")
            .is_some_and(|rest| rest.starts_with('/'))
        {
            return None;
        }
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
                    let mut ranked = query.matches(entries);
                    if self.project_prompt_root().is_some() {
                        ranked.retain(|entry| files::reference_can_complete(&query, entry));
                    }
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
        let Some(editor) = self.completion_editor() else {
            return;
        };
        let end = token.end
            + usize::from(text.ends_with(' ') && editor.text().chars().nth(token.end) == Some(' '));
        if self.project_repository_field_active() {
            let quoted_directory = entry.is_dir() && text.ends_with('"');
            self.project_repository_field_edit(quoted_directory, |editor| {
                editor.replace(token.start, end, &text, cursor)
            });
        } else if self.project_prompt_root().is_some() {
            self.project_draft_edit(|editor| editor.replace(token.start, end, &text, cursor));
        } else {
            self.editor.replace(token.start, end, &text, cursor);
            self.editor_revision += 1;
            self.reset_popup_choice();
        }
    }
}
