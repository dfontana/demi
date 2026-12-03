use super::host::{Snapshot, Subscription};
use super::text::{session_summary, slash_parts};
use super::tree::lifecycle_name;
use super::{
    ACTION_PENDING_STATUS, AgentDraft, App, DirectorCreateDialog, Focus, Foreground, Hydration,
    Link, NO_THINKING_LEVELS, NOTES_PER_TURN, Picker, PickerKind, RECONNECT, StatusKind,
    TranscriptContext, clipboard_unavailable, disconnected_status,
};
use crate::worker::{ActionEvent, Completion, Feed, Work, Worker, spawn_action, spawn_feed};
use demi_protocol::agent::{Lifecycle, Role};
use demi_protocol::control::{AgentControl, AgentControlResult, ModelsResult};
use demi_protocol::daemon::{Notification, StopMode};
use demi_protocol::event::{AgentEvent, EventEnvelope};
use demi_protocol::history::{TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, RequestId};
use demi_protocol::transcript::Transcript;
use demi_render::TranscriptView;
use std::collections::{BTreeMap, HashSet};
use std::sync::mpsc::{TryRecvError, TrySendError};
use std::time::Instant;

impl App {
    pub(super) fn apply_snapshot(&mut self, result: Result<Snapshot, String>) {
        match result {
            Ok(mut snapshot) => {
                // Keep the established baseline out of the replacement/replay
                // window, then account for the final request set once.
                let known_requests = self.inbox.known_requests.take();
                snapshot.requests.sort_by_key(|r| r.created_at);
                self.dirty |= self.agents != snapshot.agents
                    || self.inbox.requests != snapshot.requests
                    || self.primary_director_id != snapshot.primary_director_id;
                let first_snapshot = !self.authoritative_snapshot_received;
                let was_focused_primary =
                    self.selected.as_ref() == self.primary_director_id.as_ref();
                self.primary_director_id = snapshot.primary_director_id;
                self.authoritative_snapshot_received = true;
                if (first_snapshot || self.selected.is_none() || was_focused_primary)
                    && let Some(primary) = self.primary_director_id.as_ref()
                    && snapshot.agents.iter().any(|row| &row.id == primary)
                {
                    self.selected = Some(primary.clone());
                }
                self.agents = snapshot.agents;
                self.inbox.requests = snapshot.requests;
                self.inbox.bell_enabled = snapshot.notification_settings.bell;
                self.agents_changed();
                self.clamp_inbox();
                self.link.snapshot_inflight = false;
                for notification in std::mem::take(&mut self.link.snapshot_notifications) {
                    self.notify(notification);
                }
                self.inbox.known_requests = known_requests;
                self.note_requests(true);
                self.refresh_project_attention();
            }
            Err(error) => {
                self.link.snapshot_inflight = false;
                self.link.snapshot_notifications.clear();
                self.lost(disconnected_status(error));
            }
        }
    }

    /// The subscription is gone: subscribe again from the last cursor.
    pub(super) fn lost(&mut self, status: String) {
        let status = if self.panels.possible() {
            format!("{status} · Panel outcome unknown; verify before another decision")
        } else {
            status
        };
        self.dismiss_panel();
        self.close_project_reader();
        self.link.feed = None;
        self.drop_input_reporter();
        if self.link.state != Link::Subscribing {
            self.link.state = Link::Down(Instant::now() + RECONNECT);
        }
        self.link.lists_due = false;
        self.dirty |= self.link.connected || self.status != status;
        self.link.connected = false;
        self.link.problem = Some(status.clone());
        self.set_status_kind(StatusKind::Disconnected, status);
    }

    fn agents_changed(&mut self) {
        let existing: HashSet<AgentId> = self.agents.iter().map(|agent| agent.id.clone()).collect();
        if self
            .inbox
            .awaiting_custom_step
            .as_ref()
            .is_some_and(|(agent, _)| !existing.contains(agent))
        {
            self.inbox.awaiting_custom_step = None;
        }
        self.root_selection
            .retain(|root, selected| existing.contains(root) && existing.contains(selected));
        self.transcript_context
            .retain(|agent, _| existing.contains(agent));
        if self
            .pending_root_focus
            .as_ref()
            .is_some_and(|pending| existing.contains(pending))
        {
            self.pending_root_focus = None;
        }
        let selected_pending_root = self
            .pending_root_focus
            .as_ref()
            .is_some_and(|root| self.selected.as_ref() == Some(root));
        if self
            .selected
            .as_ref()
            .is_none_or(|id| !existing.contains(id))
            && !selected_pending_root
        {
            self.selected = self
                .primary_director_id
                .as_ref()
                .and_then(|primary| self.agents.iter().find(|row| &row.id == primary))
                .or_else(|| self.agents.iter().find(|row| row.role == Role::Director))
                .or_else(|| self.agents.first())
                .map(|row| row.id.clone());
        }
        self.sync_editor_agent();
        self.commands
            .retain(|id, _| self.agents.iter().any(|agent| &agent.id == id));
        self.prune_project_attention();
        if self.focus == Focus::Board
            && self
                .board
                .parent()
                .is_some_and(|parent| !self.agents.iter().any(|agent| &agent.id == parent))
        {
            self.board.close();
            self.focus = Focus::Transcript;
            self.set_status("Board parent is no longer registered".into());
        }
    }

    /// Rings for open questions not seen before. The first list only marks
    /// what is already open; pushes before it don't count.
    fn note_requests(&mut self, from_list: bool) {
        if self.inbox.known_requests.is_none() && !from_list {
            return;
        }
        let ids: HashSet<RequestId> = self.inbox.requests.iter().map(|r| r.id.clone()).collect();
        if let Some(known) = &self.inbox.known_requests {
            let new_agents: Vec<AgentId> = self
                .inbox
                .requests
                .iter()
                .filter(|request| !known.contains(&request.id))
                .map(|request| request.agent_id.clone())
                .collect();
            for agent in new_agents {
                self.inbox.bell |= self.should_ring_for(&agent);
            }
        }
        self.inbox.known_requests = Some(ids);
    }

    fn reset_transcript(&mut self) {
        self.transcript_drag = None;
        self.copied_until = None;
        self.transcript.view = TranscriptView::default();
        self.transcript.view.graphics = self.transcript.kitty;
        self.transcript.agent = None;
        self.transcript.model = Transcript::default();
        self.transcript.model_changed = false;
        self.transcript.hydration = Hydration::Loading(Vec::new());
        self.transcript.hydrate_due = false;
        self.transcript.older = None;
        self.transcript.older_due = false;
        self.transcript.previous_max = 0;
        self.transcript.restore_follow_bottom = None;
        self.dirty = true;
    }

    /// Fetch the newest page again; events meanwhile wait for it.
    pub(super) fn rehydrate(&mut self) {
        self.transcript.hydration = Hydration::Loading(Vec::new());
        self.transcript.hydrate_due = true;
        self.transcript.older_due = false;
    }

    /// Where to resume the focused agent's events after a reconnect.
    pub(super) fn since(&self) -> BTreeMap<AgentId, Cursor> {
        let zero = Cursor {
            launch: 0,
            seq: 0,
            idx: 0,
        };
        match (&self.transcript.agent, &self.transcript.hydration) {
            (Some(id), Hydration::Ready(cursor)) => {
                BTreeMap::from([(id.clone(), cursor.unwrap_or(zero))])
            }
            _ => BTreeMap::new(),
        }
    }

    pub(super) fn drain_feed(&mut self) {
        let mut ended = None;
        let mut any = false;
        if let Some(feed) = &self.link.feed {
            let mut notes = Vec::new();
            while notes.len() < NOTES_PER_TURN {
                match feed.try_recv() {
                    Ok(Feed::Note(n)) => notes.push(n),
                    Ok(Feed::Closed(e)) => {
                        ended = Some(disconnected_status(e));
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        ended = Some("Disconnected; reconnecting…".into());
                        break;
                    }
                }
            }
            any = !notes.is_empty();
            for n in notes {
                if n == Notification::Lagged {
                    // Not a lost daemon: resubscribe at once.
                    self.close_project_reader();
                    self.link.feed = None;
                    self.drop_input_reporter();
                    self.link.state = Link::Down(Instant::now());
                    self.dirty = true; // clear stale footer activity before resubscribing
                    break;
                }
                self.notify(n);
            }
        }
        if any {
            self.note_requests(false);
        }
        if let Some(status) = ended {
            self.lost(status);
        }
    }

    pub(super) fn notify(&mut self, n: Notification) {
        if self.link.snapshot_inflight {
            self.link.snapshot_notifications.push(n);
            return;
        }
        match n {
            Notification::Event(e) => self.event(e),
            Notification::Row(row) => {
                // Settlement and another owner's mark both publish the
                // actual row. It can be identical, including on a running lead.
                if row.role == Role::Worker
                    && let Some(root) = &row.parent_id
                {
                    self.project_replies_changed(root.clone());
                }
                if self
                    .agents
                    .iter()
                    .any(|old| old.id == row.id && *old == row)
                {
                    return;
                }
                let primary_demoted = self.primary_director_id.as_ref() == Some(&row.id)
                    && (row.role != Role::Director || row.parent_id.is_some())
                    && self.agents.iter().any(|previous| {
                        previous.id == row.id
                            && previous.role == Role::Director
                            && previous.parent_id.is_none()
                    });
                let deselect_demoted_primary =
                    primary_demoted && self.selected.as_ref() == Some(&row.id);
                match self.agents.iter_mut().find(|r| r.id == row.id) {
                    Some(old) => *old = row,
                    None => self.agents.push(row),
                }
                self.agents_changed();
                if primary_demoted {
                    self.link.lists_due = true;
                    if deselect_demoted_primary {
                        // Do not keep accepting prompts for a root that has
                        // just been replaced; the following snapshot selects its successor.
                        self.selected = None;
                    }
                }
                self.dirty = true;
            }
            Notification::RowRemoved(p) => {
                if self.selected.as_ref() == Some(&p.id) {
                    self.selected = self.director_root_for(&p.id).filter(|root| root != &p.id);
                    // Don't leave typing active if a live update changes the recipient.
                    if self.focus == Focus::Input {
                        self.focus = Focus::Transcript;
                    }
                }
                self.agents.retain(|r| r.id != p.id);
                self.inbox.requests.retain(|r| r.agent_id != p.id);
                self.agents_changed();
                self.clamp_inbox();
                self.dirty = true;
            }
            Notification::Resync(p) => {
                self.note_project_gap(&p.id);
                self.refresh_project_attention();
                if self.transcript.agent.as_ref() == Some(&p.id) {
                    self.set_status("Event history unavailable; refreshing transcript…".into());
                    self.dirty = true;
                    self.rehydrate();
                }
            }
            // Bridge-only pushes; the TUI never subscribes to them.
            Notification::Lagged
            | Notification::BridgeClaim(_)
            | Notification::BridgeModelScope(_)
            | Notification::BridgePanel(_) => {}
        }
    }

    pub(super) fn event(&mut self, e: EventEnvelope) {
        match &e.event {
            AgentEvent::Status { status, .. }
                if !status.is_starting_or_mid_turn()
                    && self
                        .inbox
                        .awaiting_custom_step
                        .as_ref()
                        .is_some_and(|(agent, _)| *agent == e.agent_id) =>
            {
                self.inbox.awaiting_custom_step = None;
                if self.focus == Focus::Inbox && self.inbox.requests.is_empty() {
                    self.focus = self.prior_focus;
                    self.inbox.detail_open = false;
                }
                self.dirty = true;
            }
            AgentEvent::InteractionOpen(req)
                if !self.inbox.requests.iter().any(|r| r.id == req.id) =>
            {
                let at = self
                    .inbox
                    .requests
                    .partition_point(|r| r.created_at <= req.created_at);
                self.inbox.requests.insert(at, req.clone());
                self.clamp_inbox();
                self.dirty = true;
            }
            AgentEvent::InteractionClose { request_id, .. }
                if self.inbox.requests.iter().any(|r| &r.id == request_id) =>
            {
                self.inbox.requests.retain(|r| &r.id != request_id);
                self.clamp_inbox();
                self.dirty = true;
            }
            _ => {}
        }
        if self.transcript.agent.as_ref() != Some(&e.agent_id) {
            return;
        }
        match &mut self.transcript.hydration {
            Hydration::Loading(buffer) => buffer.push(e),
            Hydration::Ready(cursor) => {
                if cursor.is_some_and(|c| e.cursor <= c) {
                    return;
                }
                *cursor = Some(e.cursor);
                self.apply_event(e);
            }
        }
    }

    /// One new event for the focused transcript (already deduplicated).
    fn apply_event(&mut self, e: EventEnvelope) {
        match e.event {
            AgentEvent::Update(u) => {
                self.transcript.model.apply(e.at, &u);
                self.transcript.model_changed = true;
            }
            AgentEvent::Hydrated => self.rehydrate(),
            _ => {}
        }
    }

    pub(super) fn hydrated(&mut self, before: Option<TranscriptPosition>, page: TranscriptPage) {
        let unavailable = (!page.unavailable_launches.is_empty()).then(|| {
            format!(
                "History incomplete for launches {:?} (missing or incomplete logs)",
                page.unavailable_launches
            )
        });
        if before.is_some() {
            // An older page: only onto the history it was asked for.
            if !matches!(self.transcript.hydration, Hydration::Ready(_))
                || self.transcript.older != before
            {
                return;
            }
            if unavailable.is_some()
                && let Some(id) = self.transcript.agent.clone()
            {
                self.note_project_gap(&id);
            }
            let added = page.transcript.entries.len();
            let width = self.hit_rects.transcript_inner.width as usize;
            let rows = self.transcript.view.layout(width).len();
            self.transcript.model.prepend(&page.transcript.entries);
            self.transcript.older = page.before;
            self.transcript.view.expanded = self
                .transcript
                .view
                .expanded
                .iter()
                .map(|i| i + added as u64)
                .collect();
            self.transcript.view.focused = self.transcript.view.focused.map(|i| i + added as u64);
            self.transcript.view.sync(self.transcript.model.entries());
            let grown = self
                .transcript
                .view
                .layout(width)
                .len()
                .saturating_sub(rows);
            self.transcript.view.scroll += grown;
            self.transcript.previous_max += grown;
            self.set_status(unavailable.unwrap_or_else(|| {
                if self.transcript.older.is_some() {
                    format!("Loaded {added} older entries")
                } else {
                    "Start of history".into()
                }
            }));
            self.dirty = true;
            return;
        }
        // A resync/reconnect arrived after this fetch started. The next
        // queued fetch must cover it; do not install the now-stale page.
        if self.transcript.hydrate_due {
            return;
        }
        let Hydration::Loading(buffer) = &mut self.transcript.hydration else {
            return;
        };
        let buffer = std::mem::take(buffer);
        self.transcript.previous_max = 0;
        self.transcript.view = TranscriptView::default();
        self.transcript.view.graphics = self.transcript.kitty;
        self.transcript.restore_follow_bottom = None;
        self.transcript.model = Transcript::from_entries(page.transcript.entries);
        self.transcript.view.sync(self.transcript.model.entries());
        if let Some(id) = self.transcript.agent.clone()
            && let Some(context) = self.transcript_context.remove(&id)
        {
            self.transcript.restore_follow_bottom =
                Some(context.restore(&mut self.transcript.view, self.transcript.model.entries()));
        }
        self.transcript.older = page.before;
        self.transcript.hydration = Hydration::Ready(page.transcript.cursor);
        self.transcript.model_changed = true;
        for e in buffer {
            self.event(e);
        }
        if let Some(notice) = unavailable {
            if let Some(id) = self.transcript.agent.clone() {
                self.note_project_gap(&id);
            }
            self.set_status(notice);
            self.dirty = true;
        }
    }

    pub(super) fn queue(&mut self, work: Work) -> bool {
        if self.mutation_pending {
            self.set_status("Action pending; not sent again. Draft retained.".into());
            return false;
        }
        let slash_draft = match &work {
            Work::Compact { id, revision, .. }
            | Work::Control { id, revision, .. }
            | Work::Configure {
                id,
                revision: Some(revision),
                ..
            } => Some((id, *revision)),
            Work::Send(submission)
                if slash_parts(&submission.text).is_some_and(|(name, _)| {
                    self.commands
                        .get(&submission.id)
                        .is_some_and(|commands| commands.iter().any(|command| command.name == name))
                }) =>
            {
                Some((&submission.id, submission.revision))
            }
            _ => None,
        };
        if let Some((id, revision)) = slash_draft {
            // Admission consumes a slash command, not completion. The
            // advanced revision makes any later reply harmless to new text.
            self.clear_sent_draft(id, revision);
            self.popup.picker = None;
            self.reset_popup_choice();
            self.dirty = true;
        }
        self.pending = Some(work);
        self.mutation_pending = true;
        self.set_status_kind(StatusKind::Progress, ACTION_PENDING_STATUS.into());
        true
    }

    pub(super) fn queue_lifecycle(&mut self, work: Work, status: String) {
        if self.mutation_pending {
            self.set_status("Another action is in progress; try again".into());
        } else if self.queue(work) {
            self.set_status_kind(StatusKind::Progress, status);
        }
    }

    pub(super) fn pump(&mut self, worker: &Worker) -> Option<Foreground> {
        self.sync_editor_agent();
        self.reconcile_project_attention();
        self.refresh_listings();
        self.check_panel_target();
        if let Some(foreground) = self.action_event() {
            return Some(foreground);
        }
        if let Ok(reply) = worker.replies.try_recv() {
            self.busy = false;
            self.dirty = true;
            self.complete(reply);
        }
        if self.transcript.agent != self.selected {
            if let Some(previous) = self
                .transcript
                .agent
                .as_ref()
                .filter(|id| self.agents.iter().any(|agent| &agent.id == *id))
                && !self.transcript.view.items.is_empty()
            {
                self.transcript_context.insert(
                    previous.clone(),
                    TranscriptContext::capture(
                        &self.transcript.view,
                        self.transcript.model.entries(),
                        self.transcript.previous_max,
                    ),
                );
            }
            self.reset_transcript();
            self.transcript.agent = self.selected.clone();
            self.transcript.hydrate_due = self.selected.is_some() && self.link.state == Link::Up;
        }
        if self.busy {
            return None;
        }
        let work = if let Some(work) = self.pending.take() {
            Some(work)
        } else if let Some(action) = self.action.as_mut().and_then(|a| a.request.take()) {
            Some(Work::Action(action))
        } else if self.mutation_pending {
            None
        } else if let Some(dialog) = self.director_create.as_mut()
            && std::mem::take(&mut dialog.repo_due)
            && let Some(generation) = dialog.repo_request
        {
            Some(Work::DirectorRepos(generation))
        } else if let Some((generation, request)) = self.board.take_due() {
            Some(Work::BoardRead {
                generation,
                request,
            })
        } else if matches!(self.link.state, Link::Down(at) if Instant::now() >= at) {
            self.link.state = Link::Subscribing;
            Some(Work::Subscribe(self.since()))
        } else if self.link.state != Link::Up {
            None
        } else if self.link.reported_presence.as_ref() != Some(&self.presence()) {
            Some(Work::Presence(self.presence()))
        } else if std::mem::take(&mut self.link.lists_due) {
            Some(Work::Snapshot)
        } else if let Some(work) = self.panel_work() {
            Some(work)
        } else if self.commands_due
            && !self.panels.active()
            && let Some(id) = self.selected.clone()
        {
            self.commands_due = false;
            Some(Work::Commands(id))
        } else if self.transcript.hydrate_due && self.selected.is_some() {
            self.transcript.hydrate_due = false;
            self.selected
                .clone()
                .map(|id| Work::Hydrate { id, before: None })
        } else if std::mem::take(&mut self.transcript.older_due) && self.transcript.older.is_some()
        {
            self.selected.clone().map(|id| Work::Hydrate {
                id,
                before: self.transcript.older,
            })
        } else {
            self.project_work()
        };
        if let Some(work) = work {
            let snapshot = matches!(&work, Work::Snapshot);
            match worker.commands.try_send(work) {
                Ok(()) => {
                    self.busy = true;
                    if snapshot {
                        self.link.snapshot_inflight = true;
                    }
                }
                Err(error) => {
                    self.mutation_pending = false;
                    let (TrySendError::Full(work) | TrySendError::Disconnected(work)) = error;
                    if matches!(work, Work::Action(_)) {
                        self.action = None;
                    }
                    if matches!(work, Work::Commands(_)) {
                        self.commands_due = true;
                    }
                    if matches!(work, Work::BoardRead { .. }) {
                        self.board.retry_due();
                    }
                    if let Work::SeeLeadReplies(params) = work {
                        self.project_receipt_done(params, Err("Host worker unavailable".into()));
                    } else {
                        self.report(Err("Host worker unavailable".into()));
                    }
                }
            }
        }
        None
    }

    pub(super) fn subscribed(&mut self, result: Result<Box<dyn Subscription>, String>) {
        match result.and_then(|mut sub| {
            let reporter = sub.input_reporter();
            Ok((spawn_feed(sub)?, reporter))
        }) {
            Ok((feed, reporter)) => {
                self.link.feed = Some(feed);
                self.link.input_reporter = reporter;
                self.link.reported_input_monotonic_ms = None;
                self.link.state = Link::Up;
                self.link.lists_due = true;
                self.link.connected = true;
                self.link.problem = None;
                if self.focus == Focus::Board {
                    self.board.refresh();
                }
                if matches!(
                    self.status_kind,
                    StatusKind::Disconnected | StatusKind::Connecting
                ) {
                    self.set_status("Connected".into());
                }
                // Resume the wire from the last cursor, and refresh the page
                // once per connection. Events arriving meanwhile are buffered
                // and deduplicated against that page's boundary.
                self.rehydrate();
            }
            Err(error) => {
                self.link.state = Link::Down(Instant::now() + RECONNECT);
                self.lost(disconnected_status(error));
            }
        }
    }

    fn action_event(&mut self) -> Option<Foreground> {
        let pending = self.action.as_mut()?;
        let event = match pending.events.as_ref()?.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                ActionEvent::Done(Err("host action ended without a result".into()))
            }
        };
        match event {
            ActionEvent::Ready(action, done) => {
                pending.ready = true;
                Some(Foreground { action, done })
            }
            ActionEvent::Done(result) => {
                let attach = pending.attach;
                self.action = None;
                match result {
                    // Attach can return with the writer lease still held by the
                    // harness. Don't make recovery instructions time-limited.
                    Ok(super::ActionOutput::Status(status)) if attach && !status.is_empty() => {
                        self.set_status_kind(StatusKind::Warning, status);
                    }
                    Ok(super::ActionOutput::Status(status)) => self.set_status(status),
                    Ok(super::ActionOutput::Review(status, notes)) => {
                        self.offer_review_notes(status, notes);
                    }
                    Err(error) if attach => {
                        self.set_status_kind(
                            StatusKind::Warning,
                            format!("Attach failed: {error}"),
                        );
                    }
                    Err(error) => self.set_status(format!("Review failed: {error}")),
                }
                self.dirty = true;
                None
            }
        }
    }

    pub(super) fn complete(&mut self, reply: Completion) {
        self.sync_editor_agent();
        match reply {
            Completion::Subscribed(result) => self.subscribed(result),
            Completion::Snapshot(result) => self.apply_snapshot(result),
            Completion::DirectorRepos(generation, result) => {
                if let Some(dialog) = self.director_create.as_mut()
                    && dialog.repo_request == Some(generation)
                {
                    dialog.repo_cursor = 0;
                    dialog.repos = Some(result);
                    self.dirty = true;
                }
            }
            Completion::DirectorCreated {
                requested_name,
                result,
            } => {
                self.mutation_pending = false;
                match result {
                    Ok(created) => {
                        self.pending_root_focus = Some(created.id.clone());
                        self.select_director_thread(&created.id);
                        self.sync_editor_agent();
                        self.set_status(format!("Created director {}", created.name));
                    }
                    Err(error) => {
                        self.quit_confirmation = None;
                        self.director_create = Some(DirectorCreateDialog {
                            name: requested_name,
                            ..DirectorCreateDialog::default()
                        });
                        self.report(Err(error));
                    }
                }
                self.dirty = true;
            }
            Completion::BoardRead {
                generation,
                request,
                result,
            } => {
                self.board.complete(generation, request, result);
                self.dirty = true;
            }
            Completion::NewLeadReplies { root, result } => self.project_new_loaded(root, result),
            Completion::LeadReplies { params, result } => self.project_page_loaded(params, result),
            Completion::SawLeadReplies { params, result } => {
                self.project_receipt_done(params, result)
            }
            Completion::Hydrated { id, before, result }
                if self.transcript.agent.as_ref() == Some(&id) =>
            {
                match result {
                    Ok(page) => self.hydrated(before, page),
                    Err(error) => {
                        self.lost(disconnected_status(format_args!("transcript: {error}")))
                    }
                }
            }
            Completion::Hydrated { .. } => {}
            Completion::Sent {
                id,
                revision,
                result,
            } => {
                self.mutation_pending = false;
                match result {
                    Ok(()) => {
                        self.clear_sent_draft(&id, revision);
                        self.clear_action_pending_status();
                    }
                    Err(error) => self.report_uncertain(error),
                }
                self.dirty = true;
            }
            Completion::Responded {
                id,
                revision,
                result,
            } => {
                self.mutation_pending = false;
                if result.is_ok()
                    && self.inbox.request.as_ref() == Some(&id)
                    && revision == self.inbox.revision
                {
                    // Not `Editor::clear`, which also enters Insert mode: an
                    // Esc pressed while this answer was in flight left it, and
                    // a late reply must not undo it.
                    self.inbox.editor.set_text("");
                    self.inbox.revision += 1;
                }
                let expects_successor = self
                    .inbox
                    .awaiting_custom_step
                    .as_ref()
                    .is_some_and(|(_, from)| *from == id);
                if result.is_err() && expects_successor {
                    self.inbox.awaiting_custom_step = None;
                }
                // Only a final answer closes the inbox. The next step of a
                // custom answer may open after this response is acknowledged.
                if result.is_ok()
                    && !expects_successor
                    && self.focus == Focus::Inbox
                    && self.inbox.requests.iter().all(|r| r.id == id)
                {
                    self.focus = self.prior_focus;
                    self.inbox.detail_open = false;
                }
                match result {
                    Ok(()) => self.clear_action_pending_status(),
                    Err(error) => self.report_uncertain(error),
                }
                self.dirty = true;
            }
            Completion::Dequeued { id, result } => {
                self.mutation_pending = false;
                let name = self.agent_name(&id);
                let result = result.map(|cleared| self.restore_queue(&id, cleared));
                match result {
                    Ok(0) => self.report(Ok(format!("Nothing of yours is queued for {name}"))),
                    Ok(n) => self.report(Ok(format!(
                        "{n} queued message(s) returned to {name}'s draft"
                    ))),
                    Err(error) => self.report_uncertain(error),
                }
            }
            Completion::Interrupted { id, result } => self.on_interrupted(id, result),
            Completion::Stopped {
                id,
                mode,
                before,
                result,
            } => {
                self.mutation_pending = false;
                let name = self.agent_name(&id);
                let verb = match mode {
                    StopMode::Park => "Park",
                    StopMode::Kill => "Kill",
                };
                self.set_status(match result {
                    Err(error) => format!("{verb} {name} refused: {error}"),
                    Ok(now) => {
                        let changed = before.as_ref() != Some(&now);
                        match (mode, &now) {
                            (StopMode::Park, Lifecycle::Parked { .. }) if changed => {
                                format!("Parked {name}")
                            }
                            (StopMode::Kill, Lifecycle::Stopped(_)) if changed => {
                                format!("Killed {name}")
                            }
                            _ => format!(
                                "{verb} {name} changed nothing: it is {}",
                                lifecycle_name(&now)
                            ),
                        }
                    }
                });
                self.dirty = true;
            }
            Completion::Removed { id, choice, result } => self.removed(&id, choice, result),
            Completion::Resumed(results) => {
                self.mutation_pending = false;
                let failed: Vec<String> = results
                    .iter()
                    .filter_map(|(id, r)| {
                        r.as_ref()
                            .err()
                            .map(|e| format!("{}: {e}", self.agent_name(id)))
                    })
                    .collect();
                self.set_status(match results.as_slice() {
                    [(id, Ok(()))] => format!("Resumed {}", self.agent_name(id)),
                    [(id, Err(error))] => {
                        format!("Resume {} refused: {error}", self.agent_name(id))
                    }
                    _ if failed.is_empty() => format!("Resumed all {} agents", results.len()),
                    _ => format!(
                        "Resumed {} of {} agents; refused: {}",
                        results.len() - failed.len(),
                        results.len(),
                        failed.join("; ")
                    ),
                });
                self.dirty = true;
            }
            Completion::Panel {
                generation,
                disconnect,
                result,
            } => self.panel_reply(generation, disconnect, result),
            Completion::Commands { id, result } => {
                let deferred = self
                    .popup
                    .deferred_slash
                    .take_if(|deferred| deferred.id == id);
                match result {
                    Ok(commands) => {
                        self.commands.insert(id.clone(), commands);
                        if let Some(submission) = deferred {
                            let selected_draft = self.selected.as_ref() == Some(&id)
                                && self.editor_agent.as_ref() == Some(&id);
                            if selected_draft && self.editor_revision == submission.revision {
                                self.submit_input(submission);
                            } else if self.status_kind == StatusKind::SlashWaiting {
                                // Keep an edited draft actionable, but clear a switched-away notice.
                                self.set_status(
                                    if selected_draft {
                                        "Slash commands loaded; press Enter to run"
                                    } else {
                                        ""
                                    }
                                    .into(),
                                );
                            }
                        }
                    }
                    Err(error) if self.selected.as_ref() == Some(&id) => {
                        self.set_status(format!("Slash commands unavailable: {error}"));
                    }
                    Err(_) => {}
                }
                self.dirty = true;
            }
            Completion::Compacted {
                id,
                revision,
                result,
            } => {
                self.mutation_pending = false;
                if result.is_ok() {
                    self.clear_sent_draft(&id, revision);
                }
                let name = self.agent_name(&id);
                self.report(result.map(|r| {
                    let before = r
                        .tokens_before
                        .map_or_else(|| "?".into(), |n| n.to_string());
                    let after = r
                        .estimated_tokens_after
                        .map_or_else(|| "?".into(), |n| n.to_string());
                    format!("Compacted {name} ({before} tokens before; ~{after} after)")
                }));
            }
            Completion::Configured {
                id,
                revision,
                result,
            } => {
                self.mutation_pending = false;
                if result.is_ok()
                    && let Some(revision) = revision
                {
                    self.clear_sent_draft(&id, revision);
                }
                let name = self.agent_name(&id);
                self.report(result.map(|r| {
                    let model = r
                        .model
                        .map_or_else(|| "model unchanged".into(), |m| format!("model {m}"));
                    let thinking = r
                        .thinking
                        .map_or_else(String::new, |t| format!(" · thinking {t}"));
                    format!("Configured {name}: {model}{thinking}")
                }));
            }
            Completion::Models {
                id,
                kind,
                revision,
                cycle,
                result,
            } => self.on_models(id, kind, revision, cycle, result),
            Completion::Controlled {
                id,
                action,
                revision,
                result,
            } => self.on_controlled(id, action, revision, result),
            Completion::Presence { presence, result } => {
                self.link.reported_presence = Some(presence);
                if let Err(error) = result {
                    eprintln!("demi: TUI presence telemetry: {error}");
                }
            }
            Completion::Action(result) => match result.and_then(spawn_action) {
                Ok(events) => {
                    if let Some(pending) = &mut self.action {
                        pending.events = Some(events);
                    }
                }
                Err(error) => {
                    let label = if self.action.take().is_some_and(|a| a.attach) {
                        "Attach"
                    } else {
                        "Review"
                    };
                    self.set_status(format!("{label} failed: {error}"));
                }
            },
        }
    }

    fn on_interrupted(&mut self, id: AgentId, result: Result<Vec<String>, String>) {
        self.mutation_pending = false;
        let during_attach = std::mem::take(&mut self.interrupt_during_attach);
        let name = self.agent_name(&id);
        let result = result.map(|cleared| self.restore_queue(&id, cleared));
        match (&self.action, result) {
            (_, Err(error)) => self.report_uncertain(error),
            (Some(pending), Ok(n)) if pending.attach && !pending.ready => {
                let restored = if n == 0 {
                    String::new()
                } else {
                    format!("; {n} queued message(s) returned to {name}'s draft")
                };
                self.set_status_kind(StatusKind::Progress, format!(
                    "Interrupt sent to {name}{restored}; attach to {} proceeds once the turn settles",
                    self.agent_name(&pending.agent)
                ));
                self.dirty = true;
            }
            // The attach it ended may already have reported its outcome.
            (_, Ok(0)) if during_attach => {}
            (_, Ok(0)) => self.report(Ok(format!("Interrupt confirmed for {name}"))),
            (_, Ok(n)) => self.report(Ok(format!(
                "Interrupted {name}; {n} queued message(s) returned to {name}'s draft"
            ))),
        }
    }

    fn on_controlled(
        &mut self,
        id: AgentId,
        action: AgentControl,
        revision: u64,
        result: Result<AgentControlResult, String>,
    ) {
        self.mutation_pending = false;
        let name = self.agent_name(&id);
        let result = result.and_then(|value| match value {
            AgentControlResult::SessionStats(stats) => {
                Ok(format!("{name}: {}", session_summary(&stats)))
            }
            AgentControlResult::SessionName { name: current } => match action {
                AgentControl::SetSessionName { name: session_name } => {
                    Ok(format!("Updated {name}'s session name to {session_name}"))
                }
                _ => Ok(current.map_or_else(
                    || format!("{name}: session has no display name"),
                    |current| format!("{name}: session {current}"),
                )),
            },
            AgentControlResult::Exported { path } => Ok(format!("{name}: exported to {path}")),
            AgentControlResult::AssistantText { text: Some(text) } => self
                .clipboard
                .set_text(text)
                .map(|()| format!("Copied {}'s last assistant response", name))
                .map_err(clipboard_unavailable),
            AgentControlResult::AssistantText { text: None } => {
                Ok(format!("{name}: no assistant response to copy"))
            }
        });
        if result.is_ok() {
            self.clear_sent_draft(&id, revision);
        }
        self.report(result);
    }

    fn on_models(
        &mut self,
        id: AgentId,
        kind: PickerKind,
        revision: Option<u64>,
        cycle: bool,
        result: Result<ModelsResult, String>,
    ) {
        self.mutation_pending = false;
        if cycle {
            if self.focus != Focus::Board {
                self.apply_next_thinking(id, result);
            }
            return;
        }
        self.popup.picker_load = None;
        if let Some(submission) = self.popup.submit_after_picker.take() {
            if self.editor_agent.as_ref() == Some(&submission.id)
                && self.editor_revision == submission.revision
            {
                self.submit_input(submission);
            }
            return;
        }
        let (query, picker_revision) = if kind == PickerKind::Model {
            let Some(load) = self.take_model_picker_load() else {
                return;
            };
            if load.agent != id || Some(load.revision) != revision {
                return;
            }
            let Some(query) = self.model_query_for(&id) else {
                return;
            };
            (query, self.editor_revision)
        } else {
            if self.focus == Focus::Board {
                self.popup.picker = None;
                return;
            }
            let Some(revision) = revision.filter(|revision| *revision == self.editor_revision)
            else {
                // Thinking retains its original exact-revision behavior.
                self.set_status(String::new());
                return;
            };
            (String::new(), revision)
        };
        match result {
            Ok(models) if self.selected.as_ref() == Some(&id) => {
                let picker = Picker::new(id, kind, models, query, picker_revision);
                if picker.all_options.is_empty() {
                    self.set_status(match kind {
                        PickerKind::Model => {
                            "No Pi scoped models; configure enabledModels in Pi".into()
                        }
                        PickerKind::Thinking => NO_THINKING_LEVELS.into(),
                    });
                } else {
                    self.quit_confirmation = None;
                    self.message.close();
                    self.popup.picker = Some(picker);
                }
            }
            Ok(_) => {}
            Err(error) => self.report(Err(error)),
        }
    }

    /// Switches the composer to the selected agent. Keep the whole editor
    /// with its draft so undo cannot pull another agent's text into this pane.
    pub(super) fn sync_editor_agent(&mut self) {
        if self.editor_agent == self.selected {
            return;
        }
        if let Some(previous) = self.editor_agent.as_ref()
            && let Some(root) = self.director_root_for(previous)
        {
            self.root_selection.insert(root, previous.clone());
        }
        self.commands_due = self.selected.is_some();
        self.popup.picker = None;
        self.take_model_picker_load();

        let was_unbound = self.editor_agent.is_none();
        if let Some(previous) = self.editor_agent.take() {
            self.editor.finish_edit();
            self.drafts.insert(
                previous,
                AgentDraft {
                    editor: std::mem::take(&mut self.editor),
                    revision: self.editor_revision,
                },
            );
        }

        if let Some(next) = self.selected.clone() {
            if let Some(draft) = self.drafts.remove(&next) {
                self.editor = draft.editor;
                self.editor_revision = draft.revision;
            } else if !was_unbound {
                self.editor_revision = 0;
            }
        } else {
            self.editor = Default::default();
            self.editor_revision = 0;
        }
        self.editor_agent = self.selected.clone();
        self.dirty = true;
    }

    fn clear_sent_draft(&mut self, id: &AgentId, revision: u64) {
        if self.editor_agent.as_ref() == Some(id) {
            if self.editor_revision == revision {
                // Keep the mode: a late reply must not undo an Esc pressed
                // while this send was in flight.
                self.editor.set_text("");
                self.editor_revision += 1;
            }
        } else if let Some(draft) = self.drafts.get_mut(id)
            && draft.revision == revision
        {
            draft.editor.set_text("");
            draft.revision += 1;
        }
    }

    /// Appends an interrupt's cleared texts to the originating agent's draft.
    fn restore_queue(&mut self, id: &AgentId, cleared: Vec<String>) -> usize {
        if cleared.is_empty() {
            return 0;
        }

        let (editor, revision) = if self.editor_agent.as_ref() == Some(id) {
            (&mut self.editor, &mut self.editor_revision)
        } else {
            let draft = self.drafts.entry(id.clone()).or_default();
            (&mut draft.editor, &mut draft.revision)
        };
        // As in Pi: the queued messages first, then whatever was being typed.
        let draft = editor.text();
        let mut restored = cleared.join("\n\n");
        if !draft.trim().is_empty() {
            restored.push_str("\n\n");
            restored.push_str(&draft);
        }
        editor.set_text(&restored);
        *revision += 1;
        self.dirty = true;
        cleared.len()
    }
}
