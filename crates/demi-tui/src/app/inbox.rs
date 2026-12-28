mod handoff;

pub(super) use handoff::Handoffs;

use super::board::safe_inline;
use super::feedback_layout::{PaneFeedback, draw_feedback_rows, form_issue, take_rows};
use super::host::OperationError;
use super::message::{RecoveryOrigin, Severity};
use super::surface;
use super::{App, ExternalEditorTarget, Focus, InputOwner, scroll_into_view};
use crate::editor::{self, Editor, Outcome};
use crate::worker::Work;
use crossterm::event::KeyCode as CrosstermKeyCode;
use crossterm::event::{KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::acp::{
    ElicitationMode, ElicitationPropertySchema, EnumOption, MultiSelectItems, PermissionOptionKind,
};
use demi_protocol::ids::{AgentId, RequestId};
use demi_protocol::interaction::{
    CloseOutcome, InteractionRequest, InteractionResponse, RequestBody,
};
use demi_protocol::meta::DemiMeta;
use demi_render::{markdown, theme};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct FormsState {
    source: Option<InteractionRequest>,
    drafts: HashMap<RequestId, RequestDraft>,
    checked: Vec<String>,
    permission_chosen: bool,
    review_changed: bool,
    // Legacy CR has no release/repeat distinction. Opening or revealing a
    // request is not consent to submit its (possibly default) answer.
    last_review_enter: Option<Instant>,
    ended: Option<EndedForm>,
    archived: Vec<EndedForm>,
    archive_index: Option<usize>,
    sent: Option<SentAnswer>,
    uncertain: HashSet<RequestId>,
    retired: HashSet<RequestId>,
}

struct RequestDraft {
    source: InteractionRequest,
    editor: Editor,
    is_text: bool,
    choice: usize,
    checked: Vec<String>,
    permission_chosen: bool,
    review_changed: bool,
}

#[derive(Clone, Copy)]
enum EndedStatus {
    Accepted,
    Denied,
    Declined,
    Expired,
    Answered,
    Cancelled,
    Unavailable,
    Closing(Option<CloseOutcome>),
}

impl EndedStatus {
    fn confirmed_here(self) -> bool {
        matches!(self, Self::Accepted | Self::Denied | Self::Declined)
    }

    fn explanation(self) -> &'static str {
        match self {
            Self::Accepted => "The answer to this request was accepted.",
            Self::Denied => "The denial of this permission was accepted.",
            Self::Declined => "The request was declined without an answer.",
            Self::Answered => {
                "The request closed as answered. Who answered and what they chose are not shown."
            }
            Self::Expired => "This request no longer accepts an answer.",
            Self::Cancelled => "This request closed without an available answer receipt.",
            Self::Unavailable => "No matching open request. No answer receipt is available here.",
            Self::Closing(_) => {
                "The request closed before our answer receipt arrived. Do not retry."
            }
        }
    }

    fn style(self) -> Style {
        match self {
            Self::Accepted => theme::OK,
            Self::Denied | Self::Declined | Self::Answered | Self::Cancelled => theme::ACCENT,
            Self::Closing(_) => theme::RUNNING,
            Self::Expired | Self::Unavailable => theme::ATTENTION,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Accepted => "Answer accepted",
            Self::Denied => "Permission denied",
            Self::Declined => "Declined · no answer",
            Self::Expired => "Request expired",
            Self::Answered => "Already answered",
            Self::Cancelled => "Request cancelled",
            Self::Unavailable => "Request no longer open",
            Self::Closing(_) => "Request closed · checking answer receipt",
        }
    }
}

#[derive(Clone)]
struct EndedForm {
    source: InteractionRequest,
    status: EndedStatus,
    text: String,
    revision: u64,
}

struct SentAnswer {
    source: InteractionRequest,
    status: EndedStatus,
}

/// Rows PageUp/PageDown scroll a request's prompt.
const PROMPT_PAGE_ROWS: u16 = 3;
// Like the issue reader, fence bursts, not slow repeats indistinguishable
// from deliberate taps in legacy terminals.
pub(super) const LEGACY_REVIEW_QUIET: Duration = Duration::from_secs(1);

fn close_status(outcome: CloseOutcome) -> EndedStatus {
    match outcome {
        CloseOutcome::Answered => EndedStatus::Answered,
        CloseOutcome::Cancelled => EndedStatus::Cancelled,
        CloseOutcome::Expired => EndedStatus::Expired,
    }
}

/// Defaults come from the open request, not from the owner's local work.
fn has_local_answer(
    form: &RequestForm,
    text: &str,
    checked: &[String],
    choice: usize,
    permission_chosen: bool,
) -> bool {
    local_answer_text(form, text)
        || checked
            != form
                .multiple
                .as_ref()
                .map(|m| m.default.as_slice())
                .unwrap_or_default()
        || choice != form.reject_choice.unwrap_or(0)
        || permission_chosen != form.reject_choice.is_some()
}

fn local_answer_text(form: &RequestForm, text: &str) -> bool {
    !text.is_empty() && text != form.initial_text.as_deref().unwrap_or_default()
}

fn same_request(a: &InteractionRequest, b: &InteractionRequest) -> bool {
    a.id == b.id
        && a.agent_id == b.agent_id
        && a.native_id == b.native_id
        && a.created_at == b.created_at
}

/// Alt+←/→ steps to the previous or next request.
fn alt_arrow_request(key: KeyEvent) -> Option<isize> {
    if key.modifiers != KeyModifiers::ALT {
        return None;
    }
    match key.code {
        CrosstermKeyCode::Left => Some(-1),
        CrosstermKeyCode::Right => Some(1),
        _ => None,
    }
}

impl App {
    pub(super) fn open_inbox(&mut self) {
        self.direct_reset_form();
        if self.focus != Focus::Inbox {
            self.prior_focus = self.focus;
        }
        self.focus = Focus::Inbox;
        // Inbox owns the viewport. Until it paints, none of the old chat
        // hit targets apply.
        self.hit_rects.input_rect = Rect::default();
        self.hit_rects.transcript_inner = Rect::default();
        self.hit_rects.slash_popup = None;
        self.inbox.detail_open = false;
        self.reset_handoff_review();
        self.inbox.request_issue = None;
        self.inbox.wheel_unpainted = false;
        self.inbox.selection_hidden = false;
        self.inbox.awaiting_custom_step = None;
        self.inbox.forms.ended = None;
        self.inbox.forms.archive_index = None;
        self.inbox_enter_released();
        self.clamp_inbox();
        self.dirty = true;
    }

    /// Open a request from Desk, Updates or Direct, never the current row as
    /// a fallback. Opening does not select its agent as a chat recipient.
    pub(super) fn open_request_by_id(&mut self, id: &RequestId) -> bool {
        let Some(index) = self.inbox.requests.iter().position(|r| &r.id == id) else {
            self.notice(Severity::Warning, "That request is no longer open");
            return false;
        };
        if self.focus != Focus::Inbox {
            self.open_inbox();
        }
        self.inbox.forms.ended = None;
        self.inbox.forms.archive_index = None;
        self.inbox_enter_released();
        self.inbox.awaiting_custom_step = None;
        self.inbox.wheel_unpainted = false;
        self.inbox.browse_choices = false;
        self.inbox.selection_hidden = false;
        self.direct_reset_form();
        self.select_inbox_request(index);
        self.inbox.detail_open = true;
        self.dirty = true;
        true
    }

    pub(super) fn inbox_detail_id(&self) -> Option<&RequestId> {
        (self.focus == Focus::Inbox && self.inbox.detail_open && self.inbox.forms.ended.is_none())
            .then_some(self.inbox.request.as_ref())
            .flatten()
    }

    pub(super) fn inbox_review_enter(&mut self, now: Instant) {
        self.inbox.forms.last_review_enter = Some(now);
    }

    pub(super) fn inbox_enter_released(&mut self) {
        self.inbox.forms.last_review_enter = None;
    }

    pub(super) fn inbox_enter_waits(&mut self, now: Instant) -> bool {
        let Some(last) = self.inbox.forms.last_review_enter.take() else {
            return false;
        };
        if now.saturating_duration_since(last) >= LEGACY_REVIEW_QUIET {
            return false;
        }
        self.inbox_review_enter(now);
        if let Some(id) = self.inbox.request.clone() {
            self.inbox_issue(&id, "Pause or release Enter, then answer.");
        }
        true
    }

    pub(super) fn exit_request_drafts(&self) -> Vec<(String, String)> {
        let forms = &self.inbox.forms;
        let label = |request: &InteractionRequest| {
            format!("{} · answer", self.agent_label(&request.agent_id, 18))
        };
        let active = forms.source.as_ref();
        let mut work: Vec<_> = forms
            .drafts
            .iter()
            .filter(|(id, draft)| {
                active.is_none_or(|r| &r.id != *id)
                    && has_local_answer(
                        &RequestForm::from_request(&draft.source),
                        &draft.editor.text(),
                        &draft.checked,
                        draft.choice,
                        draft.permission_chosen,
                    )
            })
            .map(|(id, draft)| (format!("answer:{}", id.0), label(&draft.source)))
            .collect();
        if let (Some(source), Some(form)) = (active, self.inbox.form.as_deref())
            && has_local_answer(
                form,
                &self.inbox.editor.text(),
                &forms.checked,
                self.inbox.choice_index,
                forms.permission_chosen,
            )
        {
            work.push((format!("answer:{}", source.id.0), label(source)));
        }
        for saved in forms.archived.iter().chain(&forms.ended) {
            let local = !saved.status.confirmed_here()
                && local_answer_text(&RequestForm::from_request(&saved.source), &saved.text);
            let exact = format!("answer:{}", saved.source.id.0);
            if local && !work.iter().any(|(id, _)| id == &exact) {
                work.push((exact, label(&saved.source)));
            }
        }
        self.exit_handoff_drafts(&mut work);
        work
    }

    pub(super) fn exit_answer_checks(&self) -> Vec<RequestId> {
        let forms = &self.inbox.forms;
        let mut exact: Vec<_> = forms
            .uncertain
            .difference(&forms.retired)
            .cloned()
            .collect();
        exact.sort();
        exact
    }

    pub(super) fn inbox_request_retired(&self, id: &RequestId) -> bool {
        self.inbox.forms.retired.contains(id)
    }

    pub(super) fn close_inbox_request(
        &mut self,
        agent: &AgentId,
        id: &RequestId,
        outcome: CloseOutcome,
    ) {
        if let Some(saved) = self
            .inbox
            .forms
            .archived
            .iter_mut()
            .find(|saved| &saved.source.id == id && &saved.source.agent_id == agent)
        {
            saved.status = close_status(outcome);
            if self
                .inbox
                .forms
                .ended
                .as_ref()
                .is_some_and(|e| e.source.id == *id)
                && self.inbox.forms.archive_index.is_some()
            {
                self.inbox.forms.ended = Some(saved.clone());
            }
            self.dirty = true;
        }
        if self
            .inbox
            .forms
            .drafts
            .get(id)
            .is_some_and(|draft| &draft.source.agent_id == agent)
        {
            self.archive_inactive_answer(id, close_status(outcome));
        }
        if !self
            .inbox
            .requests
            .iter()
            .any(|r| &r.id == id && &r.agent_id == agent)
        {
            // A fresh snapshot can overtake its close push.
            if let Some(ended) = self.inbox.forms.ended.as_mut()
                && &ended.source.id == id
                && &ended.source.agent_id == agent
            {
                match ended.status {
                    EndedStatus::Unavailable => ended.status = close_status(outcome),
                    EndedStatus::Closing(None) => {
                        ended.status = EndedStatus::Closing(Some(outcome))
                    }
                    _ => return,
                }
                self.dirty = true;
            }
            return;
        }
        self.inbox.forms.retired.insert(id.clone());
        self.inbox.forms.uncertain.remove(id);
        self.inbox.requests.retain(|r| &r.id != id);
        self.invalidate_desk_paint();
        self.retire_stale_inbox_submission();
        if outcome == CloseOutcome::Expired {
            self.inbox
                .awaiting_custom_step
                .take_if(|(_, from)| from == id);
        }
        if self.inbox.request.as_ref() == Some(id) && self.inbox.awaiting_custom_step.is_none() {
            let status = if self
                .inbox
                .forms
                .sent
                .as_ref()
                .is_some_and(|sent| &sent.source.id == id)
            {
                EndedStatus::Closing(Some(outcome))
            } else {
                close_status(outcome)
            };
            self.end_inbox_form(status, false);
        }
        self.clamp_inbox();
        self.dirty = true;
    }

    fn end_inbox_form(&mut self, status: EndedStatus, clear_sent_text: bool) {
        if self.focus == Focus::Inbox
            && self.inbox.detail_open
            && let Some(source) = self.inbox.forms.source.clone()
            && self
                .inbox
                .forms
                .ended
                .as_ref()
                .is_none_or(|ended| ended.source.id == source.id)
        {
            let text = if clear_sent_text || !self.selected_form().is_some_and(|f| f.is_text) {
                String::new()
            } else {
                self.inbox.editor.text()
            };
            self.inbox.forms.ended = Some(EndedForm {
                source,
                status,
                text,
                revision: self.inbox.revision,
            });
        }
    }

    /// A reply staged behind another command has not been sent yet. Drop it
    /// if the exact open request changed before the worker received it.
    fn retire_stale_inbox_submission(&mut self) {
        if let Some(Work::Respond { id, .. }) = &self.pending
            && let Some(sent) = &self.inbox.forms.sent
            && &sent.source.id == id
            && !self.inbox.requests.contains(&sent.source)
        {
            let (agent, id) = (sent.source.agent_id.clone(), id.clone());
            self.pending = None;
            self.clear_mutation_progress();
            self.answer_failed(
                agent,
                id,
                OperationError::NotAttempted("Request changed or closed".into()),
            );
        }
    }

    pub(super) fn clamp_inbox(&mut self) {
        self.retire_stale_inbox_submission();
        let successor = self
            .inbox
            .awaiting_custom_step
            .as_ref()
            .and_then(|(agent, from)| {
                (self.focus == Focus::Inbox).then_some(())?;
                self.inbox.requests.iter().position(|request| {
                    &request.agent_id == agent
                        && request_meta(request).continues_request.as_ref() == Some(from)
                })
            });
        let index = successor
            .or_else(|| {
                self.inbox
                    .request
                    .as_ref()
                    .and_then(|id| self.inbox.requests.iter().position(|r| &r.id == id))
            })
            .unwrap_or(0);
        let selected_closed = self
            .inbox
            .forms
            .source
            .as_ref()
            .is_some_and(|source| !self.inbox.requests.iter().any(|r| same_request(r, source)));
        if selected_closed
            && successor.is_none()
            && self.inbox.awaiting_custom_step.is_none()
            && self.inbox.forms.ended.is_none()
        {
            let sent = self
                .inbox
                .forms
                .sent
                .as_ref()
                .is_some_and(|sent| Some(&sent.source.id) == self.inbox.request.as_ref());
            self.end_inbox_form(
                if sent {
                    EndedStatus::Closing(None)
                } else {
                    EndedStatus::Unavailable
                },
                false,
            );
        }
        // Keep the originating request pinned during the provider's gap.
        // A list fallback is not proof of the expected continuation.
        if successor.is_some() || self.inbox.awaiting_custom_step.is_none() {
            if self.inbox.handoffs.selected.is_some() && successor.is_none() {
                self.clamp_handoffs();
            } else {
                self.select_inbox_request(index);
            }
        }
        let retired: Vec<_> = self
            .inbox
            .forms
            .drafts
            .iter()
            .filter(|(_, draft)| {
                !self
                    .inbox
                    .requests
                    .iter()
                    .any(|r| same_request(r, &draft.source))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in retired {
            self.archive_inactive_answer(&id, EndedStatus::Unavailable);
        }
        if successor.is_some() {
            self.inbox.awaiting_custom_step = None;
            self.inbox.forms.ended = None;
            self.inbox.choice_index = self
                .selected_form()
                .and_then(|f| f.custom_choice)
                .unwrap_or(0);
            self.inbox.detail_open = true;
            self.inbox_review_enter(Instant::now());
        }
    }

    pub(super) fn end_custom_answer_wait(&mut self) {
        if self.inbox.awaiting_custom_step.take().is_none() {
            return;
        }
        // The caller has evidence the provider's custom step ended, but no
        // evidence for a successor. The next request can only open from list.
        self.inbox.detail_open = false;
        self.inbox_enter_released();
        self.clamp_inbox();
        self.dirty = true;
    }

    fn archive_inactive_answer(&mut self, id: &RequestId, status: EndedStatus) {
        if let Some(draft) = self
            .inbox
            .forms
            .drafts
            .remove(id)
            .filter(|draft| draft.is_text)
        {
            let text = draft.editor.text();
            if !text.is_empty() {
                self.inbox.forms.archived.push(EndedForm {
                    source: draft.source,
                    status,
                    text,
                    revision: 0,
                });
            }
        }
    }

    fn open_saved_answer(&mut self) {
        let len = self.inbox.forms.archived.len();
        if len != 0 {
            let index = self
                .inbox
                .forms
                .archive_index
                .map_or(len - 1, |i| (i + len - 1) % len);
            self.inbox.forms.archive_index = Some(index);
            self.inbox.forms.ended = self.inbox.forms.archived.get(index).cloned();
            self.inbox.detail_open = true;
            self.dirty = true;
        }
    }

    pub(super) fn change_request(&mut self, step: isize) {
        self.inbox.browse_choices = false;
        self.inbox.selection_hidden = false;
        self.inbox.awaiting_custom_step = None;
        let n = self.inbox_count();
        if n == 0 {
            return;
        }
        let next = if step < 0 {
            (self.inbox.index + n - 1) % n
        } else {
            (self.inbox.index + 1) % n
        };
        if next == self.inbox.index {
            return;
        }
        self.inbox.forms.ended = None;
        self.select_inbox_request(next);
    }

    fn select_inbox_request(&mut self, index: usize) {
        let handoff = index
            .checked_sub(self.inbox.requests.len())
            .and_then(|i| self.inbox_handoffs().nth(i))
            .cloned();
        self.select_inbox_item(index, handoff);
    }

    fn select_inbox_item(
        &mut self,
        index: usize,
        handoff: Option<demi_protocol::project::BlockedHandoff>,
    ) {
        self.inbox.index = index;
        let next = self.inbox.requests.get(index);
        if next == self.inbox.forms.source.as_ref() && handoff == self.inbox.handoffs.selected {
            return;
        }
        let next = next.cloned();
        self.park_handoff();
        self.inbox_enter_released();
        let previous = self.inbox.forms.source.take();
        let new_form = next.as_ref().map(RequestForm::from_request).map(Arc::new);
        let old_form = std::mem::replace(&mut self.inbox.form, new_form);
        if let Some(source) = previous
            && self.inbox.requests.iter().any(|r| same_request(r, &source))
        {
            let mut editor = std::mem::take(&mut self.inbox.editor);
            editor.finish_edit();
            self.inbox.forms.drafts.insert(
                source.id.clone(),
                RequestDraft {
                    source,
                    editor,
                    is_text: old_form.is_some_and(|f| f.is_text),
                    choice: self.inbox.choice_index,
                    checked: std::mem::take(&mut self.inbox.forms.checked),
                    permission_chosen: self.inbox.forms.permission_chosen,
                    review_changed: self.inbox.forms.review_changed,
                },
            );
        }
        let draft = next
            .as_ref()
            .and_then(|r| self.inbox.forms.drafts.remove(&r.id))
            .filter(|d| next.as_ref().is_some_and(|r| same_request(r, &d.source)));
        self.inbox.request = next.as_ref().map(|r| r.id.clone());
        self.inbox.forms.source = next;
        self.inbox.revision += 1;
        self.inbox.request_issue = None;
        self.inbox.selection_hidden = false;
        self.inbox.choice_scroll = 0;
        self.inbox.browse_choices = false;
        self.inbox.prompt_scroll = 0;
        let form = self.selected_form();
        self.inbox.editor = form
            .as_deref()
            .and_then(|f| f.initial_text.as_deref())
            .map(Editor::new)
            .unwrap_or_default();
        self.inbox.choice_index = form.as_deref().and_then(|f| f.reject_choice).unwrap_or(0);
        self.inbox.forms.checked = form
            .as_deref()
            .and_then(|f| f.multiple.as_ref())
            .map(|m| m.default.clone())
            .unwrap_or_default();
        self.inbox.forms.permission_chosen =
            form.as_deref().is_some_and(|f| f.reject_choice.is_some());
        self.inbox.forms.review_changed = false;
        if let Some(draft) = draft {
            let same_form = Some(&draft.source) == self.inbox.forms.source.as_ref();
            if same_form || (draft.is_text && form.as_deref().is_some_and(|f| f.is_text)) {
                self.inbox.editor = draft.editor;
            }
            if same_form {
                self.inbox.choice_index = draft.choice;
                self.inbox.forms.checked = draft.checked;
                self.inbox.forms.permission_chosen = draft.permission_chosen;
            }
            self.inbox.forms.review_changed = !same_form || draft.review_changed;
        }
        if let Some(handoff) = handoff {
            self.restore_handoff(handoff);
        }
    }

    pub(super) fn inbox_key(&mut self, key: KeyEvent, inferred_arrow: bool) {
        if matches!(key.code, CrosstermKeyCode::Tab | CrosstermKeyCode::BackTab)
            && self.shared_key(key)
        {
            if self.focus != Focus::Inbox {
                self.inbox.awaiting_custom_step = None;
                self.inbox.forms.ended = None;
            }
            return;
        }
        if !self.inbox.detail_open {
            self.inbox_list_key(key);
        } else {
            // An inferred arrow tap can navigate, even to another request,
            // but isn't evidence that the Enter used to open it was released.
            let review_enter = self.inbox.forms.last_review_enter;
            self.inbox_detail_key(key);
            if inferred_arrow {
                self.inbox.forms.last_review_enter = review_enter;
            }
        }
    }

    /// Request navigation and host keys, only after the caller's precedence
    /// checks preserve the text editor's handling of Esc and ?.
    fn inbox_common_key(&mut self, key: KeyEvent) -> bool {
        if let Some(step) = alt_arrow_request(key) {
            self.change_request(step);
            return true;
        }
        match key.code {
            CrosstermKeyCode::Esc => self.inbox_escape(),
            CrosstermKeyCode::Char('?') => self.help = true,
            _ => return false,
        }
        true
    }

    pub(super) fn inbox_wheel(&mut self, at: Position, delta: isize) {
        if !self.inbox.detail_open && self.hit_rects.inbox_list.contains(at) {
            let next = self
                .inbox
                .index
                .saturating_add_signed(delta.signum())
                .min(self.inbox_count().saturating_sub(1));
            if next != self.inbox.index {
                self.select_inbox_request(next);
                self.inbox.wheel_unpainted = true;
            }
        } else if self.inbox.detail_open && self.hit_rects.inbox_prompt.contains(at) {
            self.inbox.prompt_scroll = self.inbox.prompt_scroll.saturating_add_signed(delta as i16);
        } else if self.inbox.detail_open && self.hit_rects.inbox_choices.contains(at) {
            self.inbox.browse_choices = true;
            self.inbox.choice_scroll = self.inbox.choice_scroll.saturating_add_signed(delta);
        } else {
            return;
        }
        self.dirty = true;
    }

    /// Detail can browse off-selection without changing the answer under
    /// Enter. Reveal the original choice before activating it.
    fn reveal_inbox_selection(&mut self) -> bool {
        if !std::mem::take(&mut self.inbox.selection_hidden) {
            return false;
        }
        self.inbox.browse_choices = false;
        self.dirty = true;
        true
    }

    /// Esc outside a custom input closes the request or leaves the inbox.
    fn inbox_escape(&mut self) {
        self.inbox.request_issue = None;
        self.inbox.selection_hidden = false;
        self.inbox.browse_choices = false;
        self.inbox.awaiting_custom_step = None;
        self.direct_reset_form();
        self.inbox_enter_released();
        let archived = self.inbox.forms.archive_index.take().is_some();
        let ended = self.inbox.forms.ended.take().is_some();
        if !self.inbox.detail_open
            || (ended
                && !archived
                && self.inbox_count() == 0
                && !self.saved_handoff_available()
                && self.inbox.forms.archived.is_empty())
        {
            self.focus = self.prior_focus;
        }
        self.inbox.detail_open = false;
        if self.inbox.handoffs.selected.is_some() {
            self.reset_handoff_review();
            self.clamp_handoffs();
        }
    }

    fn inbox_list_key(&mut self, key: KeyEvent) {
        if self.inbox_common_key(key) {
            return;
        }
        match key.code {
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => self.change_request(-1),
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => self.change_request(1),
            CrosstermKeyCode::Char('r')
                if key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
            {
                self.open_saved_answer()
            }
            CrosstermKeyCode::Char('s')
                if key.kind == KeyEventKind::Press && key.modifiers.is_empty() =>
            {
                self.open_saved_handoff()
            }
            CrosstermKeyCode::Enter
                if key.kind != KeyEventKind::Repeat
                    && self.inbox_count() != 0
                    && !self.inbox.wheel_unpainted
                    && !self.reveal_inbox_selection() =>
            {
                if let Some(request) = self.inbox.requests.get(self.inbox.index) {
                    self.open_request_by_id(&request.id.clone());
                } else if self.inbox.handoffs.selected.is_some() {
                    self.reset_handoff_review();
                    self.inbox.detail_open = true;
                    self.inbox.prompt_scroll = 0;
                    // Unlike a native request there is no RequestId for
                    // keys::key to observe. Carry the same physical Enter
                    // guard through inferred navigation to a native form.
                    self.inbox_review_enter(Instant::now());
                }
            }
            _ => {}
        }
    }

    fn inbox_detail_key(&mut self, key: KeyEvent) {
        if let Some(ended) = &self.inbox.forms.ended {
            if key.kind == KeyEventKind::Press {
                match key.code {
                    CrosstermKeyCode::Char('y')
                        if !ended.text.is_empty() && key.modifiers.is_empty() =>
                    {
                        self.yank(ended.text.clone());
                    }
                    CrosstermKeyCode::Char('r')
                        if self.inbox.forms.archive_index.is_some() && key.modifiers.is_empty() =>
                    {
                        self.open_saved_answer()
                    }
                    CrosstermKeyCode::Esc => self.inbox_escape(),
                    _ => {}
                }
            }
            return;
        }
        if self.handoff_detail_open() {
            self.handoff_key(key);
            return;
        }
        if self.inbox.awaiting_custom_step.is_some() {
            // Do not route text typed during the RPC gap to another request.
            self.inbox_common_key(key);
            return;
        }
        // An acknowledged answer may immediately expose a successor
        // request. A held key may edit or browse, but cannot answer it.
        let press = key.kind != KeyEventKind::Repeat;
        if key.code == CrosstermKeyCode::Esc
            && self
                .selected_form()
                .is_some_and(|form| form.is_custom_input)
        {
            if press {
                self.answer_inbox(true);
            }
            return;
        }
        let text_form = self.inbox_editor_active();
        if key.code == CrosstermKeyCode::Esc && (!text_form || !self.inbox.editor.is_inserting()) {
            self.inbox_common_key(key);
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == CrosstermKeyCode::Char('x')
        {
            if press {
                self.answer_inbox(true);
            }
            return;
        }
        if key.code == CrosstermKeyCode::PageDown {
            self.inbox.prompt_scroll = self.inbox.prompt_scroll.saturating_add(PROMPT_PAGE_ROWS);
            return;
        }
        if key.code == CrosstermKeyCode::PageUp {
            self.inbox.prompt_scroll = self.inbox.prompt_scroll.saturating_sub(PROMPT_PAGE_ROWS);
            return;
        }
        let bracket = match key.code {
            CrosstermKeyCode::Char('[') if !text_form => Some(-1),
            CrosstermKeyCode::Char(']') if !text_form => Some(1),
            _ => None,
        };
        if let Some(step) = alt_arrow_request(key).or(bracket) {
            if press {
                self.change_request(step);
            }
            return;
        }
        if !text_form && self.shared_key(key) {
            return;
        }
        let Some(form) = self.selected_form() else {
            self.inbox_common_key(key);
            return;
        };

        if press && key.code == CrosstermKeyCode::Enter {
            let now = Instant::now();
            if self.reveal_inbox_selection() {
                self.inbox_review_enter(now);
                return;
            }
            if self.inbox_enter_waits(now) {
                return;
            }
        }
        if text_form {
            let before = self.inbox.editor.text();
            let outcome = self.inbox.editor.handle_key(key);
            if before != self.inbox.editor.text() {
                if press {
                    self.inbox_enter_released();
                }
                self.inbox.request_issue = None;
                self.inbox.revision += 1;
            }
            if press
                && matches!(
                    key.code,
                    CrosstermKeyCode::Left
                        | CrosstermKeyCode::Right
                        | CrosstermKeyCode::Up
                        | CrosstermKeyCode::Down
                )
            {
                self.inbox_enter_released();
                self.dirty = true;
            }
            match outcome {
                Outcome::Submit(_) if press && !self.reveal_inbox_selection() => {
                    self.answer_inbox(false)
                }
                Outcome::Submit(_) => {}
                Outcome::Escape => self.inbox_escape(),
                Outcome::ExternalEditor => {
                    self.edit_externally(ExternalEditorTarget::Inbox);
                }
                Outcome::Yank(text) => self.yank(text),
                Outcome::Handled => {}
                Outcome::Ignored => {
                    self.shared_key(key);
                }
            }
            return;
        }

        match key.code {
            CrosstermKeyCode::Char('x') if press && key.modifiers.is_empty() => {
                self.answer_inbox(true)
            }
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                if press {
                    self.inbox_enter_released();
                }
                self.inbox.browse_choices = false;
                if !form.choices.is_empty() {
                    if !form.permission || self.inbox.forms.permission_chosen {
                        self.inbox.choice_index =
                            (self.inbox.choice_index + 1) % form.choices.len();
                    }
                    self.inbox.forms.permission_chosen = true;
                }
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => {
                if press {
                    self.inbox_enter_released();
                }
                self.inbox.browse_choices = false;
                if !form.choices.is_empty() {
                    if !form.permission || self.inbox.forms.permission_chosen {
                        self.inbox.choice_index =
                            (self.inbox.choice_index + form.choices.len() - 1) % form.choices.len();
                    }
                    self.inbox.forms.permission_chosen = true;
                }
            }
            CrosstermKeyCode::Char('y') if press && form.boolean && key.modifiers.is_empty() => {
                if !self.reveal_inbox_selection() {
                    self.inbox.choice_index = 0;
                    self.answer_inbox(false);
                }
            }
            CrosstermKeyCode::Char('n') if press && form.boolean && key.modifiers.is_empty() => {
                if !self.reveal_inbox_selection() {
                    self.inbox.choice_index = 1;
                    self.answer_inbox(false);
                }
            }
            CrosstermKeyCode::Char(' ')
                if press && key.modifiers.is_empty() && form.multiple.is_some() =>
            {
                if !self.reveal_inbox_selection() {
                    self.toggle_inbox_option(&form);
                    self.inbox_enter_released();
                }
            }
            CrosstermKeyCode::Enter if press && key.modifiers.is_empty() => {
                if !self.reveal_inbox_selection() {
                    self.answer_inbox(false);
                }
            }
            _ => {
                self.inbox_common_key(key);
            }
        }
    }

    pub(super) fn inbox_actionable_request(&self) -> Option<&InteractionRequest> {
        if self.inbox.forms.ended.is_some()
            || self.inbox.awaiting_custom_step.is_some()
            || self.inbox.selection_hidden
        {
            return None;
        }
        self.inbox.requests.get(self.inbox.index)
    }

    pub(super) fn inbox_selection_uses_space(&self) -> bool {
        self.focus == Focus::Inbox
            && self.inbox.detail_open
            && self.inbox.forms.ended.is_none()
            && self.selected_form().is_some_and(|f| f.multiple.is_some())
    }

    fn toggle_inbox_option(&mut self, form: &RequestForm) {
        let Some(value) = form
            .choices
            .get(self.inbox.choice_index)
            .and_then(|c| c.value.as_str())
        else {
            return;
        };
        let checked = &mut self.inbox.forms.checked;
        if let Some(i) = checked.iter().position(|v| v == value) {
            checked.remove(i);
        } else {
            checked.push(value.to_owned());
        }
        self.inbox.request_issue = None;
        self.inbox.revision += 1;
    }

    pub(super) fn answer_inbox(&mut self, cancel: bool) {
        if self.inbox.awaiting_custom_step.is_some() || self.inbox.forms.ended.is_some() {
            return;
        }
        let Some(request) = self
            .inbox
            .requests
            .get(self.inbox.index)
            .filter(|r| Some(*r) == self.inbox.forms.source.as_ref())
        else {
            return;
        };
        let request_id = request.id.clone();
        if self.inbox.forms.uncertain.contains(&request_id)
            || self.inbox_request_retired(&request_id)
        {
            self.inbox_issue(
                &request_id,
                "Answer not confirmed; inspect Issues. No retry sent.",
            );
            return;
        }
        if self
            .inbox
            .forms
            .sent
            .as_ref()
            .is_some_and(|sent| sent.source.id == request_id)
        {
            return;
        }
        if !self.command_worker_open() {
            self.answer_failed(
                request.agent_id.clone(),
                request_id,
                OperationError::NotAttempted("Host worker unavailable".into()),
            );
            return;
        }
        let Some(form) = self
            .selected_form()
            .filter(|form| cancel || form.is_text || !form.choices.is_empty())
        else {
            self.inbox_issue(&request_id, "Unsupported request kind");
            return;
        };
        if !cancel && std::mem::take(&mut self.inbox.forms.review_changed) {
            self.inbox_issue(&request_id, "Request changed; review it before answering");
            return;
        }
        if !cancel && form.permission && !self.inbox.forms.permission_chosen {
            self.inbox_issue(&request_id, "Choose a permission option with ↑ or ↓ first");
            return;
        }
        let answer = if cancel {
            Value::Null
        } else if form.is_text {
            json!(self.inbox.editor.text())
        } else if let Some(multiple) = &form.multiple {
            let checked = &self.inbox.forms.checked;
            let count = checked.len() as u64;
            if count < multiple.min {
                self.inbox_issue(
                    &request_id,
                    format!("Select at least {} options", multiple.min),
                );
                return;
            }
            if let Some(max) = multiple.max
                && count > max
            {
                self.inbox_issue(&request_id, format!("Select at most {max} options"));
                return;
            }
            Value::Array(
                form.choices
                    .iter()
                    .filter(|c| {
                        c.value
                            .as_str()
                            .is_some_and(|v| checked.iter().any(|s| s == v))
                    })
                    .map(|c| c.value.clone())
                    .collect(),
            )
        } else {
            form.choices
                .get(self.inbox.choice_index)
                .map(|c| c.value.clone())
                .unwrap_or(Value::Null)
        };
        match response_for(request, answer, cancel) {
            Ok(response) => {
                let agent_id = request.agent_id.clone();
                let expects_successor = if form.is_custom_input {
                    cancel || self.inbox.editor.text().trim().is_empty()
                } else {
                    !cancel && form.custom_choice == Some(self.inbox.choice_index)
                };
                let source = request.clone();
                let Some(authority) = self.direct_answer_fence(&agent_id, &request_id) else {
                    return;
                };
                if self.queue(Work::Respond {
                    agent: agent_id.clone(),
                    id: request_id.clone(),
                    response,
                    revision: self.inbox.revision,
                    authority,
                }) {
                    let status = if cancel {
                        EndedStatus::Declined
                    } else if form
                        .choices
                        .get(self.inbox.choice_index)
                        .is_some_and(|c| c.rejects_permission)
                    {
                        EndedStatus::Denied
                    } else {
                        EndedStatus::Accepted
                    };
                    self.inbox.forms.sent = Some(SentAnswer { source, status });
                    self.inbox.request_issue = None;
                    if expects_successor {
                        self.inbox.awaiting_custom_step = Some((agent_id, request_id));
                    }
                }
            }
            Err(_) => self.inbox_issue(&request_id, "Cannot encode this response"),
        }
    }

    pub(super) fn answer_succeeded(&mut self, agent: AgentId, id: RequestId, revision: u64) {
        let status = self
            .inbox
            .forms
            .sent
            .take_if(|sent| sent.source.id == id && sent.source.agent_id == agent)
            .map_or(EndedStatus::Accepted, |sent| sent.status);
        self.inbox.forms.retired.insert(id.clone());
        self.inbox.forms.uncertain.remove(&id);
        self.inbox.forms.drafts.remove(&id);
        let sent_draft_current =
            self.inbox.request.as_ref() == Some(&id) && revision == self.inbox.revision;
        if let Some(ended) = self.inbox.forms.ended.as_mut()
            && ended.source.id == id
        {
            ended.status = status;
            if ended.revision == revision {
                ended.text.clear();
            }
        }
        let expects_successor = self
            .inbox
            .awaiting_custom_step
            .as_ref()
            .is_some_and(|(owner, from)| *owner == agent && *from == id);
        if self.inbox.request.as_ref() == Some(&id) && !expects_successor {
            self.end_inbox_form(status, sent_draft_current);
        }
        self.inbox.requests.retain(|r| r.id != id);
        if self.inbox.forms.ended.is_none() && !expects_successor {
            self.notice(Severity::Info, status.label());
        }
        self.clamp_inbox();
        self.dirty = true;
    }

    pub(super) fn answer_failed(&mut self, agent: AgentId, id: RequestId, error: OperationError) {
        self.inbox
            .forms
            .sent
            .take_if(|sent| sent.source.id == id && sent.source.agent_id == agent);
        if let Some(ended) = self.inbox.forms.ended.as_mut()
            && ended.source.id == id
            && let EndedStatus::Closing(outcome) = ended.status
        {
            ended.status = outcome.map_or(EndedStatus::Unavailable, close_status);
        }
        if self
            .inbox
            .awaiting_custom_step
            .as_ref()
            .is_some_and(|(owner, from)| *owner == agent && *from == id)
        {
            if self
                .inbox
                .requests
                .iter()
                .any(|r| r.agent_id == agent && r.id == id)
            {
                self.inbox.awaiting_custom_step = None;
            } else {
                self.end_custom_answer_wait();
            }
        }
        match error {
            OperationError::NotAttempted(error) => {
                self.inbox_issue(&id, format!("Answer not attempted: {error}"));
            }
            OperationError::Refused(error) => {
                self.inbox_issue(&id, format!("Answer refused: {error}"));
            }
            OperationError::Unconfirmed(error) => {
                self.inbox.forms.uncertain.insert(id.clone());
                let name = self.agent_name(&agent);
                self.recovery(
                    RecoveryOrigin::Answer(agent, id.clone()),
                    Severity::Error,
                    format!("Answer to {name} not confirmed"),
                    format!("Answer to {name}’s request {id} was not confirmed: {error}. Inspect that request’s current state before answering again. Demi did not retry."),
                );
            }
        }
    }

    pub(super) fn inbox_issue(&mut self, id: &RequestId, text: impl Into<String>) {
        if self.focus == Focus::Inbox
            && self.inbox.detail_open
            && self
                .inbox
                .requests
                .get(self.inbox.index)
                .is_some_and(|request| &request.id == id)
        {
            self.inbox.request_issue = Some((id.clone(), text.into()));
            self.dirty = true;
        } else {
            self.notice(Severity::Error, text);
        }
    }

    pub(super) fn selected_form(&self) -> Option<Arc<RequestForm>> {
        self.inbox.form.clone()
    }

    pub(super) fn inbox_editor_active(&self) -> bool {
        self.editing_handoff()
            || self.inbox.detail_open
                && self.inbox.forms.ended.is_none()
                && self.inbox.awaiting_custom_step.is_none()
                && self.selected_form().is_some_and(|form| form.is_text)
    }

    #[cfg(test)]
    pub(super) fn draw_inbox(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        self.draw_inbox_pane(frame, area, &PaneFeedback::default());
    }

    pub(super) fn draw_inbox_pane(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        mut area: Rect,
        feedback: &PaneFeedback,
    ) -> Rect {
        self.hit_rects.transcript_hidden = true;
        let summary = if let Some(ended) = &self.inbox.forms.ended {
            if ended.status.confirmed_here() {
                "Receipt"
            } else {
                "Closed request"
            }
            .to_owned()
        } else {
            format!("{} open", self.inbox_count())
        };
        let divider = area.height > 4;
        let header = Rect {
            height: area.height.min(1),
            ..area
        };
        area = surface::sheet(
            frame,
            area,
            surface::title(" Inbox ", theme::FOOTER_BADGE),
            divider,
        );
        if !header.is_empty() && header.width as usize >= summary.len() + 8 {
            let summary_area = Rect::new(
                header.right() - summary.len() as u16,
                header.y,
                summary.len() as u16,
                header.height,
            );
            frame.render_widget(Paragraph::new(summary).style(theme::MUTED), summary_area);
        }
        let required = if self.inbox.detail_open {
            if area.height >= 4 { 3 } else { 2 }
        } else {
            1
        };
        let notice = feedback.draw_strip(frame, &mut area, required);
        if area.is_empty() {
            self.inbox.selection_hidden = true;
        } else if !self.inbox.detail_open {
            self.draw_inbox_list(frame, area);
        } else if let Some(ended) = &self.inbox.forms.ended {
            self.draw_ended_form(frame, area, ended);
        } else if self.handoff_detail_open() {
            self.draw_handoff(frame, area);
        } else {
            self.draw_inbox_detail(frame, area, &feedback.request);
        }
        notice
    }

    fn draw_inbox_list(&mut self, frame: &mut ratatui::Frame<'_>, mut area: Rect) {
        let help = inbox_help_area(&mut area);
        let count = self.inbox_count();
        if self.saved_handoff_available() && help.height >= 2 {
            draw_inbox_help(
                frame,
                Rect { height: 1, ..help },
                &[("s", "saved handoff replies")],
            );
        }
        if count == 0 {
            surface::draw_row(
                frame,
                area,
                surface::title("No open requests", theme::MUTED),
            );
            draw_inbox_help(
                frame,
                help,
                if self.inbox.forms.archived.is_empty() {
                    &[("Esc", "back")]
                } else {
                    &[("r", "saved answers"), ("Esc", "back")]
                },
            );
            return;
        }
        if area.is_empty() {
            return;
        }
        if area.height >= 6 {
            surface::draw_row(
                frame,
                take_rows(&mut area, 1),
                surface::title("Needs you", theme::ATTENTION),
            );
        }
        let visible_requests = count.min(usize::from(area.height));
        // A short inbox can preview the highlighted request. A long list
        // gets all available rows instead of losing a fixed preview pane.
        let preview = if usize::from(area.height) >= visible_requests + 7 {
            let list = take_rows(&mut area, visible_requests as u16);
            Some(std::mem::replace(&mut area, list))
        } else {
            None
        };
        self.hit_rects.inbox_list = area;
        let list_height = usize::from(area.height);
        let max_scroll = count.saturating_sub(list_height);
        self.inbox.scroll = self.inbox.scroll.min(max_scroll);
        scroll_into_view(&mut self.inbox.scroll, self.inbox.index, list_height);
        self.inbox.selection_hidden = list_height == 0;
        self.inbox.wheel_unpainted &= self.inbox.selection_hidden;
        let hint: &[(&str, &str)] = match (
            self.inbox.selection_hidden,
            self.inbox.forms.archived.is_empty(),
        ) {
            (true, true) => &[("Enter", "reveal"), ("↑↓", "move"), ("Esc", "back")],
            (false, true) => &[("↑↓", "move"), ("Enter", "review"), ("Esc", "back")],
            (true, false) => &[("Enter", "reveal"), ("r", "saved"), ("Esc", "")],
            (false, false) => &[("Enter", "review"), ("r", "saved"), ("Esc", "back")],
        };
        draw_inbox_help(frame, help, hint);
        let list_items = self
            .inbox
            .requests
            .iter()
            .map(|r| (&r.agent_id, Some(r), None))
            .chain(
                self.inbox_handoffs()
                    .map(|h| (&h.target.authority.lead_id, None, Some(h))),
            )
            .enumerate()
            .skip(self.inbox.scroll)
            .take(list_height)
            .map(|(i, (id, request, handoff))| {
                let agent = self.agent_label(id, (area.width as usize / 4).clamp(4, 18));
                let mark = if i == self.inbox.index {
                    theme::SELECTED_GLYPH
                } else {
                    " "
                };
                let form = request.map(RequestForm::from_request);
                let kind = form.as_ref().map_or("Handoff", RequestForm::kind_label);
                let mut line = Line::from(vec![
                    Span::styled(format!("{mark} {agent}"), theme::OWNER),
                    Span::styled(format!(" · {kind} · "), theme::MUTED),
                ]);
                let width = area
                    .width
                    .saturating_sub(line.width().min(u16::MAX as usize) as u16);
                if width != 0 {
                    let summary = if let Some(handoff) = handoff {
                        authored_rows(&handoff.body, width)
                    } else {
                        form.unwrap().summary_rows(width)
                    };
                    line.spans.extend(
                        inbox_preview(summary.into_iter(), 1, width.into())
                            .into_iter()
                            .flat_map(|row| row.spans),
                    );
                }
                let style = if i == self.inbox.index {
                    theme::HIGHLIGHT
                } else {
                    Style::default()
                };
                ListItem::new(demi_render::wrap::truncate(
                    line.style(style),
                    area.width as usize,
                ))
            })
            .collect::<Vec<_>>();
        frame.render_widget(List::new(list_items), area);
        if let (Some(preview), Some(handoff)) = (preview, &self.inbox.handoffs.selected) {
            self.draw_handoff_preview(frame, preview, handoff);
        } else if let Some(preview) = preview
            && let Some(request) = self.inbox.requests.get(self.inbox.index)
        {
            let mut preview = preview;
            take_rows(&mut preview, 1);
            let heading = self.inbox_address(request, "", preview.width);
            surface::draw_row(frame, take_rows(&mut preview, 1), heading);
            let form = RequestForm::from_request(request);
            let mut lines = inbox_preview(
                form.question_rows(preview.width).into_iter(),
                usize::from(preview.height.saturating_sub(3)).min(4),
                preview.width.into(),
            );
            lines.push(self.inbox_handler(&request.agent_id));
            frame.render_widget(Paragraph::new(lines), preview);
        }
    }

    fn draw_ended_form(&self, frame: &mut ratatui::Frame<'_>, mut area: Rect, ended: &EndedForm) {
        let title = self.inbox_address(&ended.source, "", area.width);
        let hint: &[(&str, &str)] =
            if self.inbox.forms.archive_index.is_some() && self.inbox.forms.archived.len() > 1 {
                &[("y", "copy"), ("r", "next saved"), ("Esc", "back")]
            } else if ended.text.is_empty() {
                &[("Esc", "back")]
            } else {
                &[("y", "copy answer"), ("Esc", "back")]
            };
        let help = inbox_help_area(&mut area);
        draw_inbox_help(frame, help, hint);
        let mut lines = vec![
            surface::title(ended.status.label(), ended.status.style()),
            title,
            self.inbox_handler(&ended.source.agent_id),
            Line::default(),
            Line::raw(ended.status.explanation()),
        ];
        if ended.status.confirmed_here() {
            lines.push(Line::styled("No new chat message was sent.", theme::MUTED));
        }
        if !ended.text.is_empty() {
            lines.push(Line::default());
            lines.push(surface::title(
                "Local answer text · read only",
                theme::ACCENT,
            ));
            lines.extend(surface::body(&ended.text, Style::default()));
        }
        frame.render_widget(Paragraph::new(surface::rows(lines, area.width)), area);
    }

    fn draw_inbox_detail(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        mut detail: Rect,
        feedback: &[Line<'static>],
    ) {
        if detail.height >= 3 && detail.width >= 16 {
            self.direct_paint_form();
        }
        let request = self.inbox.requests.get(self.inbox.index);
        let form = self.selected_form();
        let awaiting = self.inbox.awaiting_custom_step.is_some();
        let in_flight = request.is_some_and(|request| {
            self.inbox
                .forms
                .sent
                .as_ref()
                .is_some_and(|sent| same_request(&sent.source, request))
        });
        let uncertain =
            request.is_some_and(|request| self.inbox.forms.uncertain.contains(&request.id));
        // Pin request type/status and identity outside the scrollable question.
        // Let the wheel over this read-only context scroll the question, not
        // the choices. The native id is display-only; actions use the full id.
        let prompt_top = detail.y;
        let identity = if let Some((agent, from)) = &self.inbox.awaiting_custom_step {
            let agent = self.agent_label(agent, (detail.width as usize / 2).min(24));
            Some(inbox_identity(&agent, &compact_tail(&from.0, 12), ""))
        } else {
            request
                .zip(form.as_ref())
                .map(|(r, form)| self.inbox_address(r, form.kind_label(), detail.width))
        };
        if let Some(identity) = identity {
            if detail.height >= 4 && !awaiting {
                let (label, tone) = if uncertain {
                    ("CHECK", theme::ATTENTION)
                } else if in_flight {
                    ("SENDING", theme::RUNNING)
                } else if self.inbox.forms.review_changed {
                    ("REVIEW", theme::ATTENTION)
                } else {
                    ("OPEN", theme::OK)
                };
                let mut heading = detail_request_heading(label, tone);
                if detail.width >= 80 {
                    heading.push_span(Span::styled(" · QUESTION", theme::ACCENT.bold()));
                    if let Some((request, form)) = request.zip(form.as_ref()) {
                        let badge_width = heading.width().min(u16::MAX as usize) as u16;
                        let identity_width =
                            detail.width.saturating_sub(badge_width.saturating_add(3));
                        let identity =
                            self.inbox_address(request, form.kind_label(), identity_width);
                        heading.push_span(Span::styled(" · ", theme::MUTED));
                        heading.spans.extend(identity.spans);
                    }
                    surface::draw_row(frame, take_rows(&mut detail, 1), heading);
                } else {
                    surface::draw_row(frame, take_rows(&mut detail, 1), heading);
                    surface::draw_row(frame, take_rows(&mut detail, 1), identity);
                }
            } else if detail.height >= 3 {
                surface::draw_row(frame, take_rows(&mut detail, 1), identity);
            }
        }
        let mut feedback = feedback.to_vec();
        if let Some((id, issue)) = &self.inbox.request_issue
            && request.is_some_and(|r| &r.id == id)
        {
            feedback.insert(0, form_issue(Severity::Error, issue));
        }
        if awaiting {
            feedback.push(Line::styled(
                "Waiting for the next question step…",
                theme::RUNNING,
            ));
        }
        let reserve = u16::from(!awaiting);
        let rows = feedback
            .len()
            .min(usize::from(detail.height.saturating_sub(reserve)));
        let strip = take_rows(&mut detail, rows as u16);
        draw_feedback_rows(frame, strip, &feedback);
        if awaiting {
            let help = inbox_help_area(&mut detail);
            draw_inbox_help(frame, help, &[("Esc", "back")]);
            return;
        }
        let (Some(form), Some(request)) = (form, request) else {
            surface::draw_row(
                frame,
                detail,
                surface::title("No open requests", theme::MUTED),
            );
            return;
        };
        const DECLINE: (&str, &str) = ("Ctrl+x", "decline");
        const ANSWER: (&str, &str) = ("Enter", "answer");
        const BACK: (&str, &str) = ("Esc", "back");
        let hint: &[(&str, &str)] = if uncertain {
            &[("", "Check Issues"), BACK]
        } else if in_flight {
            &[("", "Waiting for receipt"), BACK]
        } else if form.is_custom_input {
            &[ANSWER, ("Esc", "cancels custom")]
        } else if form.is_text && self.inbox.editor.is_inserting() {
            &[ANSWER, DECLINE, ("Esc", "normal")]
        } else if form.is_text {
            &[ANSWER, DECLINE, BACK]
        } else if form.multiple.is_some() {
            &[("Space", "toggle"), ANSWER, DECLINE]
        } else if form.permission && !self.inbox.forms.permission_chosen {
            &[("↑↓", "choose first"), DECLINE]
        } else if form.permission {
            &[("↑↓", "choose"), ("Enter", "decide"), DECLINE]
        } else if form.boolean {
            &[("y/n or ↑↓ + Enter", ""), DECLINE]
        } else {
            &[("↑↓", "choose"), ANSWER, DECLINE]
        };
        let help = inbox_help_area(&mut detail);
        let (progress, tone) = if uncertain {
            ("Answer unconfirmed. No retry was sent.", theme::ATTENTION)
        } else if in_flight {
            ("Waiting for the exact request receipt.", theme::RUNNING)
        } else {
            ("Answers only this request, not the chat.", theme::MUTED)
        };
        let context = [
            Line::styled(progress, tone),
            self.inbox_handler(&request.agent_id),
        ];
        let reserve_context = if detail.height >= 9 {
            context.len() as u16 + 1
        } else {
            0
        };
        let mut context_area = Rect::new(
            detail.x,
            detail.bottom().saturating_sub(reserve_context),
            detail.width,
            reserve_context,
        );
        detail.height -= reserve_context;
        let show_section_labels = detail.height >= 8 && detail.width >= 30;
        if show_section_labels && detail.width < 80 {
            let heading = take_rows(&mut detail, 1);
            surface::draw_row(frame, heading, surface::title("Question", theme::ACCENT));
        }
        let mut prompt_rows = form.question_rows(detail.width);
        if let Some(description) = &form.description {
            prompt_rows.extend(authored_rows(description, detail.width));
        }
        if !form.permission_scope.is_empty() {
            if show_section_labels {
                prompt_rows.push(surface::title("Scope", theme::ACCENT));
            }
            prompt_rows.extend(surface::rows(
                form.permission_scope
                    .iter()
                    .map(|(label, value)| surface::field(label, value)),
                detail.width,
            ));
        }
        let mut answer_intro = Vec::new();
        if show_section_labels {
            answer_intro.push(surface::title("Your answer", theme::ACCENT));
        }
        if show_section_labels && form.permission {
            answer_intro.push(Line::styled(
                "Deny is a decision. Decline selects nothing.",
                surface::CONSEQUENCE,
            ));
        }
        if show_section_labels && let Some(multiple) = &form.multiple {
            let mut state = format!("{} selected", self.inbox.forms.checked.len());
            if multiple.min > 0 {
                state.push_str(&format!(" · min {}", multiple.min));
            }
            if let Some(max) = multiple.max {
                state.push_str(&format!(" · max {max}"));
            }
            answer_intro.push(Line::styled(state, theme::MUTED));
        }
        if show_section_labels && self.inbox.forms.review_changed {
            answer_intro.push(Line::styled(
                "Request changed · review before answering",
                theme::ATTENTION,
            ));
        }
        let answer_intro = surface::rows(answer_intro, detail.width);
        let intro_height = answer_intro.len().min(u16::MAX as usize) as u16;
        // Keep question and scope together when possible, but reserve the
        // answer label and a useful editor/choice viewport at phone sizes.
        let answer_min = if detail.height >= intro_height.saturating_add(5) {
            3
        } else {
            1
        };
        let prompt_height = detail
            .height
            .saturating_sub(intro_height)
            .saturating_sub(answer_min)
            .min((detail.height / 2).max(2))
            .min(prompt_rows.len().min(u16::MAX as usize) as u16);
        let prompt_area = take_rows(&mut detail, prompt_height);
        if detail.height >= intro_height.saturating_add(4)
            && prompt_rows.len() == prompt_height as usize
        {
            take_rows(&mut detail, 1);
        }
        let answer_intro_area = take_rows(&mut detail, intro_height);
        frame.render_widget(Paragraph::new(answer_intro), answer_intro_area);
        let mut answer_area = detail;
        self.hit_rects.inbox_prompt = if prompt_area.is_empty() {
            Rect::default()
        } else {
            Rect::new(
                prompt_area.x,
                prompt_top,
                prompt_area.width,
                prompt_area.bottom() - prompt_top,
            )
        };
        let max_scroll = prompt_rows
            .len()
            .saturating_sub(prompt_area.height as usize)
            .min(u16::MAX as usize) as u16;
        self.inbox.prompt_scroll = self.inbox.prompt_scroll.min(max_scroll);
        frame.render_widget(
            Paragraph::new(
                prompt_rows
                    .into_iter()
                    .skip(self.inbox.prompt_scroll as usize)
                    .take(prompt_area.height as usize)
                    .collect::<Vec<_>>(),
            ),
            prompt_area,
        );
        self.inbox.selection_hidden = answer_area.is_empty();
        if form.is_text {
            if answer_area.height >= 5 && !context_area.is_empty() {
                context_area.y = answer_area.y + 4;
                answer_area.height = 4;
            }
            let active = self.input_owner() == InputOwner::Pane;
            if let Some(cursor) =
                editor::draw_inline(&mut self.inbox.editor, answer_area, frame.buffer_mut())
                && active
            {
                frame.set_cursor_position(cursor);
            }
        } else if form.choices.is_empty() {
            let unsupported = surface::rows(
                [
                    surface::title("Unsupported request type", theme::ATTENTION),
                    surface::action("Ctrl+x", "declines without an answer", theme::MUTED),
                ],
                answer_area.width,
            );
            frame.render_widget(Paragraph::new(unsupported), answer_area);
        } else {
            let mut lines = Vec::new();
            let mut selected_row = 0;
            for (i, choice) in form.choices.iter().enumerate() {
                let selected = i == self.inbox.choice_index
                    && (!form.permission || self.inbox.forms.permission_chosen);
                if selected {
                    selected_row = lines.len();
                }
                let style = if selected {
                    theme::ATTENTION_BOLD
                } else {
                    Style::default()
                };
                let mark = if selected { theme::SELECTED_GLYPH } else { " " };
                let number = if form.multiple.is_some() {
                    let checked = choice
                        .value
                        .as_str()
                        .is_some_and(|value| self.inbox.forms.checked.iter().any(|s| s == value));
                    format!("{mark} [{}] ", if checked { "x" } else { " " })
                } else {
                    format!("{mark} {}. ", i + 1)
                };
                lines.extend(choice.rows(number, style, answer_area.width));
            }
            if !context_area.is_empty() && lines.len() < answer_area.height as usize {
                // Short choice sets stay with the question and consequence.
                // Long sets keep the independent scroll region.
                answer_area.height = lines.len() as u16;
                context_area.y = answer_area.bottom();
            }
            let height = answer_area.height as usize;
            self.hit_rects.inbox_choices = answer_area;
            if self.inbox.browse_choices {
                self.inbox.choice_scroll = self
                    .inbox
                    .choice_scroll
                    .min(lines.len().saturating_sub(height));
            } else {
                scroll_into_view(&mut self.inbox.choice_scroll, selected_row, height);
            }
            self.inbox.selection_hidden |= self.inbox.browse_choices
                && !(self.inbox.choice_scroll..self.inbox.choice_scroll + height)
                    .contains(&selected_row);
            frame.render_widget(
                Paragraph::new(
                    lines
                        .into_iter()
                        .skip(self.inbox.choice_scroll)
                        .take(height)
                        .collect::<Vec<_>>(),
                ),
                answer_area,
            );
        }
        if !context_area.is_empty() {
            take_rows(&mut context_area, 1);
            frame.render_widget(
                Paragraph::new(
                    context
                        .into_iter()
                        .map(|line| demi_render::wrap::truncate(line, context_area.width as usize))
                        .collect::<Vec<_>>(),
                ),
                context_area,
            );
        }
        let extra: &[(&str, &str)] = if max_scroll > 0 && !form.is_custom_input {
            &[("PgUp/Dn", "prompt"), BACK]
        } else if form.is_custom_input || form.is_text || in_flight || uncertain {
            &[]
        } else {
            &[BACK]
        };
        draw_inbox_help(
            frame,
            help,
            if self.inbox.selection_hidden {
                &[("Enter", "reveal"), ("↑↓", "move"), BACK]
            } else {
                hint
            },
        );
        if help.height >= 2 {
            let mut actions = vec![("", "Actions")];
            actions.extend_from_slice(extra);
            draw_inbox_help(frame, Rect { height: 1, ..help }, &actions);
        }
    }

    fn inbox_address(&self, request: &InteractionRequest, kind: &str, width: u16) -> Line<'static> {
        let width = width as usize;
        let kind = if width >= 30 { kind } else { "" };
        let kind_width = if kind.is_empty() { 0 } else { 3 + kind.width() };
        let id = request_tag(request, (width / 4).clamp(4, 12));
        let budget = width.saturating_sub(8 + kind_width + id.width());
        let agent = self.agent_label(&request.agent_id, budget);
        inbox_identity(&agent, &id, kind)
    }

    fn inbox_handler(&self, requester: &AgentId) -> Line<'static> {
        use demi_protocol::authority::ProjectHandler;
        if let Some(authority) = self.direct_ready_authority(requester) {
            return match authority.handler {
                ProjectHandler::Director => surface::field(
                    "Handler",
                    &format!(
                        "{} · delegated",
                        self.agent_label(&authority.director_id, 16)
                    ),
                ),
                ProjectHandler::Owner => surface::field("Handler", "you · direct work"),
            };
        }
        if self.telemetry_current()
            && self.agent_telemetry(requester).is_some_and(|row| {
                row.role == demi_protocol::agent::Role::Director && row.parent_id.is_none()
            })
        {
            return Line::styled("Director · General", theme::MUTED);
        }
        self.direct_handler_label(requester).map_or_else(
            || Line::styled("Project handler not verified here", theme::MUTED),
            |label| surface::field("Handler", label),
        )
    }
}

fn detail_request_heading(status: &str, tone: Style) -> Line<'static> {
    Line::from(vec![
        Span::styled("REQUEST", theme::ACCENT.bold()),
        Span::styled(" · ", theme::MUTED),
        Span::styled(status.to_owned(), tone.bold()),
    ])
}

fn inbox_identity(agent: &str, id: &str, kind: &str) -> Line<'static> {
    let mut spans = vec![
        Span::styled("From ", theme::ACCENT.bold()),
        Span::styled(agent.to_owned(), theme::OWNER),
        Span::styled(" · ", theme::MUTED),
        Span::styled(id.to_owned(), theme::CODE),
    ];
    if !kind.is_empty() {
        spans.push(Span::styled(format!(" · {kind}"), theme::ACCENT.bold()));
    }
    Line::from(spans)
}

/// Authored explanations may use Markdown; a syntax-only document still needs
/// a visible fallback. Never call this for an ID, choice title, permission
/// scope, or the owner's answer.
fn authored_rows(text: &str, width: u16) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let lines = markdown::render_document(text, width.into());
    if lines.is_empty() && !text.trim().is_empty() {
        surface::rows(surface::body(text, Style::default()), width)
    } else {
        lines
    }
}

fn request_tag(request: &InteractionRequest, width: usize) -> String {
    // Native ID is a display label only. All actions use the full request ID.
    compact_tail(&request.native_id, width)
}

pub(super) fn compact_tail(text: &str, width: usize) -> String {
    let text = safe_inline(text);
    if text.width() <= width {
        return text;
    }
    let mut tail = Vec::new();
    let mut used = 0;
    for part in text.graphemes(true).rev() {
        used += part.width();
        if used >= width {
            break;
        }
        tail.push(part);
    }
    tail.reverse();
    format!("…{}", tail.concat())
}

fn inbox_help_area(area: &mut Rect) -> Rect {
    if area.height < 4 {
        return Rect::default();
    }
    let rows = if area.height >= 9 { 2 } else { 1 };
    let hint = Rect::new(area.x, area.bottom() - rows, area.width, rows);
    area.height -= rows;
    hint
}

fn draw_inbox_help(frame: &mut ratatui::Frame<'_>, area: Rect, actions: &[(&str, &str)]) {
    if area.is_empty() {
        return;
    }
    let mut line = Line::default();
    for &(key, verb) in actions {
        if !line.spans.is_empty() {
            line.push_span(Span::styled(" · ", theme::MUTED));
        }
        let key = if area.width < 42 {
            key.replace("Ctrl+x", "^X").replace("Enter", "↵")
        } else {
            key.to_owned()
        };
        // A compact key alone and a read-only status are not key/verb pairs.
        if key.is_empty() {
            line.push_span(surface::literal(verb, theme::MUTED));
        } else if verb.is_empty() {
            line.push_span(surface::literal(&key, theme::ACCENT.bold()));
        } else {
            line.spans
                .extend(surface::action(&key, verb, theme::ACCENT).spans);
        }
    }
    surface::draw_row(
        frame,
        Rect::new(area.x, area.bottom() - 1, area.width, 1),
        line,
    );
}

fn inbox_preview(
    mut lines: impl Iterator<Item = Line<'static>>,
    height: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let mut visible: Vec<_> = lines.by_ref().take(height).collect();
    if lines.next().is_some()
        && let Some(last) = visible.last_mut()
    {
        last.push_span(Span::raw("…"));
        *last = demi_render::wrap::truncate(std::mem::take(last), width);
    }
    visible
}

#[derive(Clone, Debug)]
pub(super) struct Choice {
    pub(super) value: Value,
    pub(super) label: String,
    description: Option<String>,
    permission_effect: Option<&'static str>,
    rejects_permission: bool,
}

impl Choice {
    fn plain(value: &str) -> Self {
        Self {
            value: json!(value),
            label: value.into(),
            description: None,
            permission_effect: None,
            rejects_permission: false,
        }
    }

    fn titled(option: &EnumOption) -> Self {
        Self {
            value: json!(option.value),
            label: option.title.clone(),
            description: option.description.clone(),
            permission_effect: None,
            rejects_permission: false,
        }
    }

    fn rows(&self, prefix: String, style: Style, width: u16) -> Vec<Line<'static>> {
        let mut line = Line::from(vec![
            Span::styled(prefix, theme::ACCENT.patch(style)),
            surface::literal(&self.label, style),
        ]);
        if let Some(effect) = self.permission_effect {
            line.push_span(Span::styled(" · ", theme::MUTED));
            line.push_span(Span::styled(effect, theme::ATTENTION));
        }
        let mut rows = surface::rows([line], width);
        if let Some(description) = &self.description {
            let indent = u16::from(width > 4) * 2;
            rows.extend(
                authored_rows(description, width - indent)
                    .into_iter()
                    .map(|mut row| {
                        if indent != 0 && !row.spans.is_empty() {
                            row.spans.insert(0, Span::raw("  "));
                        }
                        row
                    }),
            );
        }
        rows
    }
}

#[derive(Clone, Debug)]
struct Multiple {
    default: Vec<String>,
    min: u64,
    max: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct RequestForm {
    pub(super) message: String,
    description: Option<String>,
    // These fields describe what a tool call is actually being allowed to do.
    // They are never part of the Markdown document.
    permission_scope: Vec<(&'static str, String)>,
    pub(super) choices: Vec<Choice>,
    pub(super) initial_text: Option<String>,
    pub(super) is_text: bool,
    pub(super) boolean: bool,
    permission: bool,
    reject_choice: Option<usize>,
    multiple: Option<Multiple>,
    custom_choice: Option<usize>,
    is_custom_input: bool,
}

fn request_meta(request: &InteractionRequest) -> DemiMeta {
    match &request.body {
        RequestBody::Elicitation(elicitation) => DemiMeta::read(elicitation.meta.as_ref()),
        RequestBody::Permission(_) => DemiMeta::default(),
    }
}

impl RequestForm {
    pub(super) fn from_request(request: &InteractionRequest) -> RequestForm {
        let mut form = Self {
            message: request_message(request),
            ..Self::default()
        };
        match &request.body {
            RequestBody::Permission(permission) => {
                form.permission = true;
                form.choices = permission
                    .options
                    .iter()
                    .map(|option| {
                        let (effect, rejects_permission) = match option.kind {
                            PermissionOptionKind::AllowOnce => ("Allow once", false),
                            PermissionOptionKind::AllowAlways => ("Allow and remember", false),
                            PermissionOptionKind::RejectOnce => ("Deny once", true),
                            PermissionOptionKind::RejectAlways => ("Deny and remember", true),
                            _ => ("Provider decision", false),
                        };
                        Choice {
                            value: json!(option.option_id),
                            label: option.name.clone(),
                            description: None,
                            permission_effect: (option.name != effect).then_some(effect),
                            rejects_permission,
                        }
                    })
                    .collect();
                // Do not default to a permanent denial or any kind of grant.
                form.reject_choice = permission
                    .options
                    .iter()
                    .position(|option| option.kind == PermissionOptionKind::RejectOnce);
                let fields = &permission.tool_call.fields;
                if let Some(locations) = &fields.locations {
                    form.permission_scope.extend(
                        locations
                            .iter()
                            .map(|l| ("Path", l.path.display().to_string())),
                    );
                }
                if let Some(input) = &fields.raw_input {
                    form.permission_scope.push(("Input", input.to_string()));
                }
                if let Some(content) = &fields.content
                    && !content.is_empty()
                    && let Ok(content) = serde_json::to_string(content)
                {
                    form.permission_scope.push(("Details", content));
                }
            }
            RequestBody::Elicitation(elicitation) => {
                let ElicitationMode::Form(mode) = &elicitation.mode else {
                    return form;
                };
                let schema = &mode.requested_schema;
                if schema
                    .required
                    .as_ref()
                    .is_some_and(|keys| keys.iter().any(|k| k != "answer"))
                {
                    return form;
                }
                match schema.properties.get("answer") {
                    Some(ElicitationPropertySchema::String(p)) => {
                        form.description = p.description.clone();
                        if let Some(values) = &p.enum_values {
                            form.choices =
                                values.iter().map(|value| Choice::plain(value)).collect();
                        } else if let Some(values) = &p.one_of {
                            form.choices = values.iter().map(Choice::titled).collect();
                        } else {
                            form.is_text = true;
                            form.initial_text = p.default.clone();
                        }
                    }
                    Some(ElicitationPropertySchema::Boolean(p)) => {
                        form.description = p.description.clone();
                        form.boolean = true;
                        form.choices = [(true, "Yes"), (false, "No")]
                            .into_iter()
                            .map(|(value, label)| Choice {
                                value: json!(value),
                                label: label.into(),
                                description: None,
                                permission_effect: None,
                                rejects_permission: false,
                            })
                            .collect();
                    }
                    Some(ElicitationPropertySchema::Array(p)) => {
                        form.description = p.description.clone();
                        form.choices = match &p.items {
                            MultiSelectItems::String(items) => {
                                items.values.iter().map(|s| Choice::plain(s)).collect()
                            }
                            MultiSelectItems::Titled(items) => {
                                items.options.iter().map(Choice::titled).collect()
                            }
                            _ => return form,
                        };
                        let mut seen = HashSet::new();
                        form.choices.retain(|c| seen.insert(c.value.clone()));
                        let mut defaults = HashSet::new();
                        form.multiple = Some(Multiple {
                            default: p
                                .default
                                .iter()
                                .flatten()
                                .filter(|s| seen.contains(&json!(s)) && defaults.insert(*s))
                                .cloned()
                                .collect(),
                            min: p.min_items.unwrap_or(0),
                            max: p.max_items,
                        });
                    }
                    _ => {}
                }
                let meta = request_meta(request);
                form.custom_choice = meta.custom_answer_option.and_then(|option| {
                    form.choices
                        .iter()
                        .position(|choice| choice.value == option)
                });
                form.is_custom_input = form.is_text && meta.continues_request.is_some();
            }
        }
        form
    }

    fn question_rows(&self, width: u16) -> Vec<Line<'static>> {
        if self.permission {
            surface::rows([surface::title(&self.message, theme::ATTENTION)], width)
        } else {
            authored_rows(&self.message, width)
        }
    }

    fn summary_rows(&self, width: u16) -> Vec<Line<'static>> {
        if self.permission {
            self.question_rows(width)
        } else {
            // One list row per request. Render only the first source line here;
            // the selected preview and actual inspector render the whole document.
            authored_rows(self.message.lines().next().unwrap_or(""), width)
        }
    }

    fn kind_label(&self) -> &'static str {
        if self.permission {
            "Permission"
        } else if self.is_text {
            "Text"
        } else if self.boolean {
            "Yes / No"
        } else if self.multiple.is_some() {
            "Multiple"
        } else if !self.choices.is_empty() {
            "Choice"
        } else {
            "Question"
        }
    }
}

pub(super) fn request_message(request: &InteractionRequest) -> String {
    match &request.body {
        RequestBody::Permission(permission) => format!(
            "Allow {}?",
            permission
                .tool_call
                .fields
                .title
                .as_deref()
                .unwrap_or("tool operation")
        ),
        RequestBody::Elicitation(elicitation) => elicitation.message.clone(),
    }
}

pub(super) fn response_for(
    request: &InteractionRequest,
    answer: Value,
    cancel: bool,
) -> Result<InteractionResponse, serde_json::Error> {
    let wire = match &request.body {
        RequestBody::Elicitation(_) if cancel => {
            json!({"kind":"elicitation","response":{"action":"cancel"}})
        }
        RequestBody::Elicitation(_) => {
            json!({"kind":"elicitation","response":{"action":"accept","content":{"answer":answer}}})
        }
        RequestBody::Permission(_) if cancel => {
            json!({"kind":"permission","response":{"outcome":{"outcome":"cancelled"}}})
        }
        RequestBody::Permission(_) => {
            json!({"kind":"permission","response":{"outcome":{"outcome":"selected","optionId":answer}}})
        }
    };
    serde_json::from_value(wire)
}
