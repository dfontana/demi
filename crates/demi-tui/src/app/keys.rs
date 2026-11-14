use super::*;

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
        let key = input_key(key)?;
        self.transcript_drag = None;
        self.sync_editor_agent();
        self.tree_free_scroll = false;
        // Cancel the prefix before modal/focus routing, but let Esc continue to
        // the same handler it would have reached without a pending leader.
        if key.code == CrosstermKeyCode::Esc && self.leader_deadline.is_some() {
            self.clear_leader();
        }
        if self.route_kill_confirmation(key) {
            return None;
        }
        if self.route_picker_key(key) {
            return None;
        }
        if self.route_alt_up(key) {
            return None;
        }
        if self.route_interrupt_key(key) {
            return None;
        }
        if self.route_help_key(key) {
            return None;
        }

        // A pending leader takes the next key in every pane, the inbox
        // included, so `space x` can never reach an inbox form as `x`.
        if self.leader_deadline.is_some() && !self.expire_leader(Instant::now()) {
            self.clear_leader();
            return self.leader_key(key);
        }

        if self.focus == Focus::Inbox {
            self.inbox_key(key, worker);
            return None;
        }

        if self.focus != Focus::Input && self.shared_key(key) {
            return None;
        }

        match self.focus {
            Focus::Tree => self.tree_key(key),
            Focus::Transcript => self.transcript_key(key),
            Focus::Input => self.input_key(key, worker),
            Focus::Inbox => unreachable!(),
        }
    }

    fn route_kill_confirmation(&mut self, key: KeyEvent) -> bool {
        if let StatusKind::ConfirmKill(id) = &self.status_kind {
            if key.code == CrosstermKeyCode::Char('y') && key.modifiers.is_empty() {
                let id = id.clone();
                let name = self.agent_name(&id);
                let work = self.stop_work(id, StopMode::Kill);
                self.queue_lifecycle(work, format!("Killing {name}…"));
            } else {
                self.cancel_kill();
            }
            return true;
        }
        false
    }

    fn route_picker_key(&mut self, key: KeyEvent) -> bool {
        if self.popup.picker.is_some() {
            self.picker_key(key);
            return true;
        }
        false
    }

    fn route_alt_up(&mut self, key: KeyEvent) -> bool {
        // Pi's alt+up: take the queued messages back into the draft; the
        // running turn continues.
        if key.modifiers == KeyModifiers::ALT
            && key.code == CrosstermKeyCode::Up
            && self.focus != Focus::Inbox
        {
            let owners = |a: &&AgentRow| a.queued.iter().any(owner_queued);
            match self.selected.clone() {
                // Nothing of the owner's queued: clearing would only requeue the rest.
                Some(id)
                    if !self
                        .agents
                        .iter()
                        .filter(|a| a.id == id)
                        .any(|a| owners(&a)) =>
                {
                    self.set_status(format!(
                        "Nothing of yours is queued for {}",
                        self.agent_name(&id)
                    ));
                }
                Some(id) => {
                    let status = format!("Taking back {}'s queued messages…", self.agent_name(&id));
                    self.queue_lifecycle(Work::Dequeue(id), status);
                }
                None => self.set_status(NO_FOCUSED_AGENT.into()),
            }
            return true;
        }
        false
    }

    fn route_interrupt_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == CrosstermKeyCode::Char('c')
        {
            let target = if self.focus == Focus::Inbox {
                self.inbox
                    .requests
                    .get(self.inbox.inbox_index)
                    .map(|r| r.agent_id.clone())
            } else {
                self.selected.clone()
            };
            if let Some(id) = target {
                if !self.mutation_pending {
                    self.interrupt_during_attach = self.action.is_some();
                }
                self.queue(Work::Interrupt(id));
            } else {
                self.set_status("No focused agent to interrupt".into());
            }
            return true;
        }
        false
    }

    fn route_help_key(&mut self, key: KeyEvent) -> bool {
        if self.popup.help {
            match key.code {
                CrosstermKeyCode::Esc
                | CrosstermKeyCode::Enter
                | CrosstermKeyCode::Char('?' | 'q') => {
                    self.popup.help = false;
                    self.popup.help_scroll = 0;
                }
                // The narrow overlay is one scrolling column.
                CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                    self.popup.help_scroll = self.popup.help_scroll.saturating_add(1);
                }
                CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => {
                    self.popup.help_scroll = self.popup.help_scroll.saturating_sub(1);
                }
                _ => {}
            }
            return true;
        }
        false
    }

    fn picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = self.popup.picker.as_mut() else {
            return;
        };
        let count = picker.options.len();
        match key.code {
            CrosstermKeyCode::Esc => {
                self.popup.picker = None;
                self.set_status("Picker closed; draft retained".into());
            }
            CrosstermKeyCode::Up | CrosstermKeyCode::Char('k') => {
                picker.index = picker.index.saturating_sub(1);
            }
            CrosstermKeyCode::Down | CrosstermKeyCode::Char('j') => {
                picker.index = picker.index.saturating_add(1).min(count.saturating_sub(1));
            }
            CrosstermKeyCode::Enter => {
                let picker = self.popup.picker.take().expect("picker open");
                let selected = &picker.options[picker.index];
                let (model, thinking, status) = match picker.kind {
                    PickerKind::Model => {
                        let label = selected.detail.as_deref().unwrap_or_else(|| {
                            selected.value.split_once('/').expect("provider/id").1
                        });
                        (
                            Some(selected.value.clone()),
                            None,
                            format!(
                                "Switching model for {} to {label}…",
                                self.agent_name(&picker.agent)
                            ),
                        )
                    }
                    PickerKind::Thinking => (
                        None,
                        Some(selected.value.clone()),
                        format!(
                            "Setting {} thinking to {}…",
                            self.agent_name(&picker.agent),
                            selected.label
                        ),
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

    pub(super) fn shared_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            CrosstermKeyCode::Tab => self.cycle_focus(),
            CrosstermKeyCode::BackTab => self.cycle_thinking(),
            CrosstermKeyCode::Char(' ') => {
                self.leader_deadline = Some(Instant::now() + LEADER_TIMEOUT);
            }
            CrosstermKeyCode::Char('?') => self.popup.help = true,
            CrosstermKeyCode::Char('i') => self.focus_input(),
            CrosstermKeyCode::Char('r') if self.focus != Focus::Inbox => self.open_inbox(),
            CrosstermKeyCode::Char('q') if self.focus == Focus::Tree => self.quit = true,
            _ => return false,
        }
        true
    }

    fn clear_leader(&mut self) {
        self.leader_deadline = None;
        self.dirty = true;
    }

    /// Expire a pending leader prefix. The event loop calls this while idle,
    /// and key handling checks it too so the first post-timeout key is normal.
    pub(super) fn expire_leader(&mut self, now: Instant) -> bool {
        if self.leader_deadline.is_some_and(|deadline| now >= deadline) {
            self.clear_leader();
            true
        } else {
            false
        }
    }

    pub(super) fn leader_key(&mut self, key: KeyEvent) -> Option<HostAction> {
        // Any Control modifier is special; all other modifiers are ignored.
        let trigger = (key.code, key.modifiers.contains(KeyModifiers::CONTROL));
        let Some(binding) = LEADER.iter().find(|binding| binding.trigger == trigger) else {
            self.set_status(UNKNOWN_LEADER_KEY.into());
            return None;
        };
        match (binding.action, self.selected.clone()) {
            (
                LeaderAction::Attach
                | LeaderAction::Park
                | LeaderAction::Kill
                | LeaderAction::Resume,
                None,
            ) => {
                self.set_status(NO_AGENT_SELECTED.into());
                None
            }
            (LeaderAction::Attach, Some(id)) => Some(HostAction::Attach(id)),
            (LeaderAction::Park, Some(id)) => {
                let status = format!("Parking {}…", self.agent_name(&id));
                let work = self.stop_work(id, StopMode::Park);
                self.queue_lifecycle(work, status);
                None
            }
            (LeaderAction::Kill, Some(id)) => {
                let prompt = format!(
                    "Kill {}? It ends the process now. y confirms; any other key cancels",
                    self.agent_name(&id)
                );
                self.set_status_kind(StatusKind::ConfirmKill(id), prompt);
                None
            }
            (LeaderAction::Resume, Some(id)) => {
                let status = format!("Resuming {}…", self.agent_name(&id));
                self.queue_lifecycle(Work::Resume(vec![id]), status);
                None
            }
            (LeaderAction::Inbox, _) => {
                if self.focus != Focus::Inbox {
                    self.open_inbox();
                }
                None
            }
            (LeaderAction::ResumeAll, _) => {
                self.resume_all();
                None
            }
            (LeaderAction::Help, _) => {
                self.popup.help = true;
                None
            }
        }
    }

    /// Whether the visible footer is still the kill confirmation.
    pub(super) fn kill_armed(&self) -> bool {
        matches!(self.status_kind, StatusKind::ConfirmKill(_))
    }

    pub(super) fn cancel_kill(&mut self) {
        if let StatusKind::ConfirmKill(id) = &self.status_kind {
            self.set_status(format!("Kill {} cancelled", self.agent_name(id)));
            self.dirty = true;
        }
    }

    fn stop_work(&self, id: AgentId, mode: StopMode) -> Work {
        let before = self
            .agents
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.lifecycle.clone());
        Work::Stop { id, mode, before }
    }

    /// Resume every `interrupted` agent; only ever on the owner's request.
    fn resume_all(&mut self) {
        let ids = resume_all_order(&self.agents);
        if ids.is_empty() {
            self.set_status("No interrupted agents to resume".into());
            return;
        }
        let status = format!("Resuming {} interrupted agent(s)…", ids.len());
        self.queue_lifecycle(Work::Resume(ids), status);
    }

    fn tree_key(&mut self, key: KeyEvent) -> Option<HostAction> {
        match key.code {
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => self.move_tree(1),
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => self.move_tree(-1),
            CrosstermKeyCode::Char('J') => self.jump_needing_input(true),
            CrosstermKeyCode::Char('K') => self.jump_needing_input(false),
            CrosstermKeyCode::Enter => {
                // Narrow terminals show one pane at a time: Enter opens the
                // selected agent's transcript; h/l fold there.
                if self.hit_rects.narrow {
                    if self.selected.is_some() {
                        self.focus = Focus::Transcript;
                    }
                } else {
                    self.toggle_tree_row();
                }
            }
            CrosstermKeyCode::Char('h') | CrosstermKeyCode::Left => self.fold_tree_row(true),
            CrosstermKeyCode::Char('l') | CrosstermKeyCode::Right => self.fold_tree_row(false),
            CrosstermKeyCode::PageUp => self.move_tree(-(PAGE_ROWS as isize)),
            CrosstermKeyCode::PageDown => self.move_tree(PAGE_ROWS as isize),
            CrosstermKeyCode::Char('g') => self.focus_director(),
            _ => {}
        }
        None
    }

    fn transcript_key(&mut self, key: KeyEvent) -> Option<HostAction> {
        match key.code {
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                self.transcript_state.transcript.scroll =
                    self.transcript_state.transcript.scroll.saturating_add(1)
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => self.scroll_up(1),
            CrosstermKeyCode::PageDown => self.transcript_state.transcript.scroll += PAGE_ROWS,
            CrosstermKeyCode::PageUp => self.scroll_up(PAGE_ROWS),
            CrosstermKeyCode::Char('.') => {
                let h = self
                    .hit_rects
                    .transcript_inner
                    .height
                    .saturating_sub(TRANSCRIPT_FOCUS_STEP_RESERVED_ROWS)
                    as usize;
                self.transcript_state.transcript.focus_step(true, h);
            }
            CrosstermKeyCode::Char(',') => {
                let h = self
                    .hit_rects
                    .transcript_inner
                    .height
                    .saturating_sub(TRANSCRIPT_FOCUS_STEP_RESERVED_ROWS)
                    as usize;
                self.transcript_state.transcript.focus_step(false, h);
            }
            CrosstermKeyCode::Enter => self.transcript_state.transcript.toggle_focused(),
            CrosstermKeyCode::Char('i') => self.focus_input(),
            // Narrow terminals hide the tree behind the transcript.
            CrosstermKeyCode::Esc if self.hit_rects.narrow => self.focus = Focus::Tree,
            _ => {}
        }
        None
    }

    pub(super) fn input_key(
        &mut self,
        event: KeyEvent,
        worker: Option<&Worker>,
    ) -> Option<HostAction> {
        if self.route_input_history(event) {
            return None;
        }
        let plain = event.modifiers.is_empty() || event.modifiers == KeyModifiers::SHIFT;
        self.clear_path_status();
        if self.route_at_completion(event, plain) {
            return None;
        }
        if self.route_slash_completion(event, plain) {
            return None;
        }
        if self.route_slash_tab_completion(event) {
            return None;
        }
        self.input_editor_key(event, worker)
    }

    fn route_input_history(&mut self, event: KeyEvent) -> bool {
        if event.code == CrosstermKeyCode::BackTab {
            self.cycle_thinking();
            return true;
        }
        if event.modifiers.is_empty()
            && matches!(event.code, CrosstermKeyCode::Up | CrosstermKeyCode::Down)
            && self.recall_history(event.code == CrosstermKeyCode::Up)
        {
            return true;
        }
        false
    }

    fn clear_path_status(&mut self) {
        if matches!(
            self.status_kind,
            StatusKind::PathChoice | StatusKind::PathWaiting
        ) {
            self.set_status(String::new());
        }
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
                self.set_status_kind(StatusKind::PathWaiting, PATH_WAITING.into());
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
            CrosstermKeyCode::Up if count > 0 => {
                self.popup.slash_index = step_popup(self.popup.slash_index, count, true);
                self.popup.slash_chosen = true;
                true
            }
            CrosstermKeyCode::Down if count > 0 => {
                self.popup.slash_index = step_popup(self.popup.slash_index, count, false);
                self.popup.slash_chosen = true;
                true
            }
            CrosstermKeyCode::Enter | CrosstermKeyCode::Tab
                if count > 0 && event.modifiers.is_empty() =>
            {
                self.accept_path(token, query, matches);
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
            CrosstermKeyCode::Up => {
                self.popup.slash_index = step_popup(self.popup.slash_index, count, true);
                self.popup.slash_chosen = true;
                true
            }
            CrosstermKeyCode::Down => {
                self.popup.slash_index = step_popup(self.popup.slash_index, count, false);
                self.popup.slash_chosen = true;
                true
            }
            // Enter runs the exact, only or chosen command; an ambiguous
            // prefix (or a bare `/`) waits for a choice instead of guessing.
            CrosstermKeyCode::Enter
                if event.modifiers.is_empty() && !self.accept_slash_match(false) =>
            {
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    fn route_slash_tab_completion(&mut self, event: KeyEvent) -> bool {
        event.code == CrosstermKeyCode::Tab
            && event.modifiers.is_empty()
            && self.complete_slash_command()
    }

    fn input_editor_key(&mut self, event: KeyEvent, worker: Option<&Worker>) -> Option<HostAction> {
        let before = self.editor.text();
        let outcome = editor_key(event).map_or(Outcome::Ignored, |key| self.editor.handle_key(key));
        let text = self.editor.text();
        if text != before {
            self.editor_revision += 1;
            self.popup.slash_index = 0;
            self.popup.slash_chosen = false;
            if let Some(id) = self.selected.clone() {
                if text.starts_with('/') && !self.popup.commands.contains_key(&id) {
                    self.popup.commands_due = true;
                }
                // `/model ` or `/thinking `: open the picker as soon as the
                // space is typed; esc keeps the draft for typed arguments.
                if text.strip_suffix(' ') == Some(before.as_str())
                    && self.editor.is_inserting()
                    && let Some(name) = text.strip_prefix('/').and_then(|t| t.strip_suffix(' '))
                    && !name.contains(char::is_whitespace)
                    && let Some(command) = self
                        .popup
                        .commands
                        .get(&id)
                        .and_then(|commands| commands.iter().find(|c| c.name == name))
                        .filter(|c| {
                            matches!(c.action, CommandAction::Model | CommandAction::Thinking)
                        })
                        .cloned()
                {
                    let revision = self.editor_revision;
                    self.run_slash_command(id, text, SendMode::Auto, revision, command, "");
                    if self.mutation_pending {
                        self.popup.picker_load = Some(revision);
                    }
                    return None;
                }
            }
        }
        match outcome {
            Outcome::Submit(kind) => {
                let Some(id) = self.selected.clone() else {
                    self.set_status(NO_FOCUSED_AGENT.into());
                    return None;
                };
                let mode = match kind {
                    SubmitKind::Default => SendMode::Auto,
                    SubmitKind::FollowUp => SendMode::FollowUp,
                };
                let text = self.editor.text();
                if text.trim().is_empty() {
                    self.set_status("Message is empty".into());
                } else if self.popup.picker_load.is_some() && self.mutation_pending {
                    // Typed straight through `/thinking high`: run it once the
                    // picker's load returns, rather than refusing it.
                    self.popup.submit_after_picker = Some(PendingSubmit {
                        agent: id,
                        text,
                        mode,
                        revision: self.editor_revision,
                    });
                } else {
                    self.submit_input(id, text, mode, self.editor_revision);
                }
            }
            Outcome::Escape => self.focus = Focus::Tree,
            Outcome::ExternalEditor => {
                self.edit_externally(ExternalEditorTarget::Input, worker);
            }
            Outcome::Yank(text) => self.yank(text),
            Outcome::Handled => {}
            Outcome::Ignored => {
                self.shared_key(event);
            }
        }
        None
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
            self.set_status(NO_FOCUSED_AGENT.into());
            return true;
        };
        let Some(commands) = self.popup.commands.get(&id) else {
            self.popup.commands_due = true;
            self.set_status(SLASH_LOADING.into());
            self.dirty = true;
            return true;
        };
        if !commands
            .iter()
            .any(|command| command.name.starts_with(body))
        {
            self.set_status(format!("No slash command starts with /{body}"));
        } else if self.accept_slash_match(true) {
            self.set_status(format!("Completed {}", self.editor.text()));
        }
        self.dirty = true;
        true
    }

    pub(super) fn submit_input(
        &mut self,
        id: AgentId,
        text: String,
        mode: SendMode,
        revision: u64,
    ) {
        if text.trim_start().starts_with('!') {
            self.set_status("Pi shell commands are attach-only; use `space a`".into());
            self.dirty = true;
            return;
        }
        let history = self.history.entry(id.clone()).or_default();
        if history.last() != Some(&text) {
            history.push(text.clone());
            if history.len() > HISTORY {
                history.remove(0);
            }
        }
        self.history_pos = None;
        if slash_parts(&text).is_some() && !self.popup.commands.contains_key(&id) {
            self.popup.deferred_slash = Some(PendingSubmit {
                agent: id,
                text,
                mode,
                revision,
            });
            self.popup.commands_due = true;
            self.set_status_kind(StatusKind::SlashWaiting, SLASH_WAITING.into());
            self.dirty = true;
            return;
        }
        if let Some((name, arguments)) = slash_parts(&text)
            && let Some(command) = self
                .popup
                .commands
                .get(&id)
                .and_then(|commands| commands.iter().find(|command| command.name == name))
                .cloned()
        {
            let arguments = arguments.to_owned();
            self.run_slash_command(id, text, mode, revision, command, &arguments);
            return;
        }
        self.queue(Work::Send {
            id,
            text,
            mode,
            revision,
        });
    }

    fn run_slash_command(
        &mut self,
        id: AgentId,
        text: String,
        mode: SendMode,
        revision: u64,
        command: AgentCommand,
        arguments: &str,
    ) {
        let name = self.agent_name(&id);
        match command.action {
            CommandAction::Prompt => {
                self.queue(Work::Send {
                    id,
                    text,
                    mode,
                    revision,
                });
            }
            CommandAction::AttachOnly => {
                self.set_status(format!(
                    "Pi command `/{}` needs Pi's TUI; attach with `space a`",
                    command.name
                ));
                self.dirty = true;
            }
            CommandAction::Compact => {
                let instructions = (!arguments.is_empty()).then(|| arguments.to_owned());
                self.queue_lifecycle(
                    Work::Compact {
                        id,
                        instructions,
                        revision,
                    },
                    format!("Compacting {name}…"),
                );
            }
            CommandAction::Model if arguments.is_empty() => {
                self.queue_lifecycle(
                    Work::Models {
                        id,
                        kind: PickerKind::Model,
                        revision: Some(revision),
                        cycle: false,
                    },
                    format!("Loading models for {name}…"),
                );
            }
            CommandAction::Model => self.queue_lifecycle(
                Work::Configure {
                    id,
                    model: Some(arguments.to_owned()),
                    thinking: None,
                    revision: Some(revision),
                },
                format!("Switching {name}'s model…"),
            ),
            CommandAction::Thinking if arguments.is_empty() => {
                self.queue_lifecycle(
                    Work::Models {
                        id,
                        kind: PickerKind::Thinking,
                        revision: Some(revision),
                        cycle: false,
                    },
                    format!("Loading thinking levels for {name}…"),
                );
            }
            CommandAction::Thinking => self.queue_lifecycle(
                Work::Configure {
                    id,
                    model: None,
                    thinking: Some(arguments.to_owned()),
                    revision: Some(revision),
                },
                format!("Changing {name}'s thinking level…"),
            ),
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
                        id,
                        action,
                        revision,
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
                        self.set_status(format!("`/{}` takes no arguments", command.name));
                        self.dirty = true;
                        return;
                    }
                };
                self.queue_lifecycle(
                    Work::Control {
                        id,
                        action,
                        revision,
                    },
                    format!("Running /{} for {name}…", command.name),
                );
            }
        }
    }

    /// Tab: tree → transcript → inbox → input. The inbox is skipped while it
    /// has no requests; entering it remembers the pane Esc returns to.
    fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            Focus::Tree => Focus::Transcript,
            Focus::Transcript if self.inbox.requests.is_empty() => Focus::Input,
            Focus::Transcript => {
                self.prior_focus = Focus::Transcript;
                self.inbox.inbox_detail_open = false;
                self.clamp_inbox();
                Focus::Inbox
            }
            Focus::Inbox => Focus::Input,
            Focus::Input => Focus::Tree,
        };
    }

    /// Focus the input ready to type, as `i` promises: an input left in
    /// Normal or Select mode is put back in Insert, as Helix's `i` would.
    fn focus_input(&mut self) {
        self.focus = Focus::Input;
        if !self.editor.is_inserting()
            && let Some(key) = editor_key(KeyEvent::new(
                CrosstermKeyCode::Char('i'),
                KeyModifiers::NONE,
            ))
        {
            self.editor.handle_key(key);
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
            self.set_status(NO_AGENT_SELECTED.into());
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
            Err(error) => return self.report(Err(error)),
        };
        let levels = &models.thinking_levels;
        if levels.is_empty() {
            self.set_status(NO_THINKING_LEVELS.into());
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
        let commands = self.popup.commands.get(self.selected.as_ref()?)?;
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
                self.set_status(format!(
                    "{} commands start with /{body}; choose with ↑/↓",
                    matches.len()
                ));
                return false;
            }
            prefix
        };
        let completed = format!("/{name}");
        if self.editor.text() != completed {
            self.editor.set_text(&completed);
            self.editor_revision += 1;
        }
        self.popup.slash_index = 0;
        self.popup.slash_chosen = false;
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
            self.set_status_kind(StatusKind::PathChoice, PATH_CHOICE.into());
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
        self.popup.slash_index = 0;
        self.popup.slash_chosen = false;
    }
}

pub(super) fn editor_key(event: KeyEvent) -> Option<Key> {
    let code = match event.code {
        CrosstermKeyCode::Char(c) => KeyCode::Char(c),
        CrosstermKeyCode::Enter => KeyCode::Enter,
        CrosstermKeyCode::Esc => KeyCode::Esc,
        CrosstermKeyCode::Backspace => KeyCode::Backspace,
        CrosstermKeyCode::Delete => KeyCode::Delete,
        CrosstermKeyCode::Tab | CrosstermKeyCode::BackTab => KeyCode::Tab,
        CrosstermKeyCode::Left => KeyCode::Left,
        CrosstermKeyCode::Right => KeyCode::Right,
        CrosstermKeyCode::Up => KeyCode::Up,
        CrosstermKeyCode::Down => KeyCode::Down,
        CrosstermKeyCode::Home => KeyCode::Home,
        CrosstermKeyCode::End => KeyCode::End,
        _ => return None,
    };
    Some(Key {
        code,
        ctrl: event.modifiers.contains(KeyModifiers::CONTROL),
        alt: event.modifiers.contains(KeyModifiers::ALT),
        shift: event.modifiers.contains(KeyModifiers::SHIFT),
    })
}
