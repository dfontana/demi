use super::board::safe_inline;
use super::feedback_layout::{PaneFeedback, draw_feedback_rows, form_issue, take_rows};
use super::host::OperationError;
use super::message::{RecoveryOrigin, Severity};
use super::{
    App, ExternalEditorTarget, Focus, INBOX_PROMPT_HEIGHT_PERCENT, InputOwner, scroll_into_view,
};
use crate::editor::{self, Editor, Outcome};
use crate::worker::{Work, Worker};
use crossterm::event::KeyCode as CrosstermKeyCode;
use crossterm::event::{KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::ids::{AgentId, RequestId};
use demi_protocol::interaction::{InteractionRequest, InteractionResponse, RequestBody};
use demi_protocol::meta::DemiMeta;
use demi_render::theme;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};
use serde_json::{Value, json};
use std::sync::Arc;

/// Rows PageUp/PageDown scroll a request's prompt.
const PROMPT_PAGE_ROWS: u16 = 3;

/// alt+←/→ step to the previous or next request.
fn alt_arrow_request(key: KeyEvent) -> Option<isize> {
    if !key.modifiers.contains(KeyModifiers::ALT) {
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
        self.prior_focus = self.focus;
        self.focus = Focus::Inbox;
        // The next draw gives Inbox the main view and redraws the separate
        // composer. Until then, none of the old chat hit targets apply.
        self.hit_rects.input_rect = Rect::default();
        self.hit_rects.transcript_inner = Rect::default();
        self.hit_rects.slash_popup = None;
        self.inbox.detail_open = false;
        self.inbox.request_issue = None;
        self.inbox.browse_list = false;
        self.inbox.selection_hidden = false;
        self.inbox.awaiting_custom_step = None;
        self.clamp_inbox();
    }

    pub(super) fn clamp_inbox(&mut self) {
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
        self.inbox.index = successor
            .or_else(|| {
                self.inbox
                    .request
                    .as_ref()
                    .and_then(|id| self.inbox.requests.iter().position(|r| &r.id == id))
            })
            .unwrap_or(0);
        self.refresh_form();
        let identity = self
            .inbox
            .requests
            .get(self.inbox.index)
            .map(|r| r.id.clone());
        if identity != self.inbox.request {
            self.reset_inbox_editor();
        }
        self.inbox.choice_index = self.selected_form().map_or(0, |form| {
            if successor.is_some() {
                form.custom_choice.unwrap_or(0)
            } else {
                self.inbox
                    .choice_index
                    .min(form.choices.len().saturating_sub(1))
            }
        });
        if successor.is_some() {
            self.inbox.awaiting_custom_step = None;
            self.inbox.detail_open = true;
        }
    }

    pub(super) fn change_request(&mut self, step: isize) {
        self.inbox.browse_list = false;
        self.inbox.browse_choices = false;
        self.inbox.selection_hidden = false;
        self.inbox.awaiting_custom_step = None;
        if self.inbox.requests.is_empty() {
            return;
        }
        let n = self.inbox.requests.len();
        let next = if step < 0 {
            (self.inbox.index + n - 1) % n
        } else {
            (self.inbox.index + 1) % n
        };
        if next == self.inbox.index {
            return;
        }
        self.inbox.index = next;
        self.inbox.choice_index = 0;
        self.refresh_form();
        self.reset_inbox_editor();
    }

    pub(super) fn reset_inbox_editor(&mut self) {
        self.inbox.request = self
            .inbox
            .requests
            .get(self.inbox.index)
            .map(|r| r.id.clone());
        self.inbox.revision += 1;
        self.inbox.choice_index = 0;
        self.inbox.request_issue = None;
        self.inbox.choice_scroll = 0;
        self.inbox.browse_choices = false;
        self.inbox.prompt_scroll = 0;
        self.inbox.editor = self
            .selected_form()
            .and_then(|form| form.initial_text.clone())
            .as_deref()
            .map(Editor::new)
            .unwrap_or_default();
    }

    pub(super) fn inbox_key(&mut self, key: KeyEvent, worker: Option<&Worker>) {
        if matches!(key.code, CrosstermKeyCode::Tab | CrosstermKeyCode::BackTab)
            && self.shared_key(key)
        {
            if key.code == CrosstermKeyCode::Tab {
                self.inbox.awaiting_custom_step = None;
            }
            return;
        }
        if !self.inbox.detail_open {
            self.inbox_list_key(key);
        } else {
            self.inbox_detail_key(key, worker);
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
            self.inbox.browse_list = true;
            self.inbox.scroll = self.inbox.scroll.saturating_add_signed(delta);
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

    /// A wheel can browse off-selection without retargeting Enter or
    /// replacing an answer draft. Show the original choice before activating it.
    fn reveal_inbox_selection(&mut self) -> bool {
        if !std::mem::take(&mut self.inbox.selection_hidden) {
            return false;
        }
        self.inbox.browse_list = false;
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
        if self.inbox.detail_open {
            self.inbox.detail_open = false;
        } else {
            self.focus = self.prior_focus;
        }
    }

    fn inbox_list_key(&mut self, key: KeyEvent) {
        if self.inbox_common_key(key) {
            return;
        }
        match key.code {
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => self.change_request(-1),
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => self.change_request(1),
            CrosstermKeyCode::Enter
                if key.kind != KeyEventKind::Repeat
                    && !self.inbox.requests.is_empty()
                    && !self.reveal_inbox_selection() =>
            {
                self.inbox.detail_open = true;
            }
            _ => {}
        }
    }

    fn inbox_detail_key(&mut self, key: KeyEvent, worker: Option<&Worker>) {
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
            self.change_request(step);
            return;
        }
        if !text_form && self.shared_key(key) {
            return;
        }
        let Some(form) = self.selected_form() else {
            self.inbox_common_key(key);
            return;
        };

        if text_form {
            let before = self.inbox.editor.text();
            let outcome = self.inbox.editor.handle_key(key);
            if before != self.inbox.editor.text() {
                self.inbox.request_issue = None;
                self.inbox.revision += 1;
            }
            match outcome {
                Outcome::Submit(_) if press => self.answer_inbox(false),
                Outcome::Submit(_) => {}
                Outcome::Escape => self.inbox_escape(),
                Outcome::ExternalEditor => {
                    self.edit_externally(ExternalEditorTarget::Inbox, worker);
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
            CrosstermKeyCode::Char('x') if press => self.answer_inbox(true),
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                self.inbox.browse_choices = false;
                if !form.choices.is_empty() {
                    self.inbox.choice_index = (self.inbox.choice_index + 1) % form.choices.len();
                }
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => {
                self.inbox.browse_choices = false;
                if !form.choices.is_empty() {
                    self.inbox.choice_index =
                        (self.inbox.choice_index + form.choices.len() - 1) % form.choices.len();
                }
            }
            CrosstermKeyCode::Char('y') if press && form.boolean => {
                self.inbox.choice_index = 0;
                self.answer_inbox(false);
            }
            CrosstermKeyCode::Char('n') if press && form.boolean => {
                self.inbox.choice_index = 1;
                self.answer_inbox(false);
            }
            CrosstermKeyCode::Enter if press => {
                if !self.reveal_inbox_selection() {
                    self.answer_inbox(false);
                }
            }
            _ => {
                self.inbox_common_key(key);
            }
        }
    }

    pub(super) fn answer_inbox(&mut self, cancel: bool) {
        if self.inbox.awaiting_custom_step.is_some() {
            return;
        }
        let Some(request) = self.inbox.requests.get(self.inbox.index) else {
            return;
        };
        let request_id = request.id.clone();
        if self.command_lane == super::sync::CommandLane::Closed {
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
        let answer = if form.is_text {
            json!(self.inbox.editor.text())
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
                if self.queue(Work::Respond {
                    agent: agent_id.clone(),
                    id: request_id.clone(),
                    response,
                    revision: self.inbox.revision,
                }) {
                    self.inbox.request_issue = None;
                    if expects_successor {
                        self.inbox.awaiting_custom_step = Some((agent_id, request_id));
                    }
                }
            }
            Err(_) => self.inbox_issue(&request_id, "Cannot encode this response"),
        }
    }

    pub(super) fn answer_failed(&mut self, agent: AgentId, id: RequestId, error: OperationError) {
        self.inbox
            .awaiting_custom_step
            .take_if(|(owner, from)| *owner == agent && *from == id);
        match error {
            OperationError::NotAttempted(error) => {
                self.inbox_issue(&id, format!("Answer not attempted: {error}"));
            }
            OperationError::Refused(error) => {
                self.inbox_issue(&id, format!("Answer refused: {error}"));
            }
            OperationError::Unconfirmed(error) => {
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

    /// Converts the selected request once, whenever the selection or the
    /// request set changes (a snapshot can change a request in place).
    pub(super) fn refresh_form(&mut self) {
        self.inbox.form = self
            .inbox
            .requests
            .get(self.inbox.index)
            .map(|request| Arc::new(RequestForm::from_request(request)));
    }

    pub(super) fn inbox_editor_active(&self) -> bool {
        self.inbox.detail_open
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
        area: Rect,
        feedback: &PaneFeedback,
    ) -> Rect {
        self.hit_rects.transcript_hidden = true;
        let borders = if area.height <= 4 {
            Borders::TOP | Borders::LEFT | Borders::RIGHT
        } else {
            Borders::ALL
        };
        let outer = Block::default()
            .title(" Inbox ")
            .borders(borders)
            .border_style(theme::ATTENTION);
        let mut inner = outer.inner(area);
        frame.render_widget(outer, area);
        let required = if self.inbox.detail_open { 2 } else { 1 };
        let notice = feedback.draw_strip(frame, &mut inner, required);
        if !self.inbox.detail_open {
            self.draw_inbox_list(frame, inner);
        } else {
            self.draw_inbox_detail(frame, inner, &feedback.request);
        }
        notice
    }

    fn draw_inbox_list(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        if self.inbox.requests.is_empty() {
            frame.render_widget(Paragraph::new("No open requests"), area);
            return;
        }
        if area.is_empty() {
            return;
        }
        self.hit_rects.inbox_list = area;
        let list_height = usize::from(area.height);
        let max_scroll = self.inbox.requests.len().saturating_sub(list_height);
        self.inbox.scroll = self.inbox.scroll.min(max_scroll);
        if !self.inbox.browse_list {
            scroll_into_view(&mut self.inbox.scroll, self.inbox.index, list_height);
        }
        self.inbox.selection_hidden = self.inbox.browse_list
            && !(self.inbox.scroll..self.inbox.scroll + list_height).contains(&self.inbox.index);
        let list_items = self
            .inbox
            .requests
            .iter()
            .enumerate()
            .skip(self.inbox.scroll)
            .take(list_height)
            .map(|(i, request)| {
                let agent = self
                    .agents
                    .iter()
                    .find(|a| a.id == request.agent_id)
                    .map_or("?", |a| a.name.as_str());
                let message = request_message(request).replace('\n', " ");
                let line = Line::from(vec![
                    Span::styled(format!("{agent} "), theme::ACCENT),
                    Span::raw(message),
                ]);
                let style = if i == self.inbox.index {
                    theme::HIGHLIGHT
                } else {
                    Style::default()
                };
                ListItem::new(line.style(style))
            })
            .collect::<Vec<_>>();
        frame.render_widget(List::new(list_items), area);
    }

    fn draw_inbox_detail(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        mut detail: Rect,
        feedback: &[Line<'static>],
    ) {
        let request = self.inbox.requests.get(self.inbox.index);
        let mut feedback = feedback.to_vec();
        if let Some((id, issue)) = &self.inbox.request_issue
            && request.is_some_and(|r| &r.id == id)
        {
            feedback.insert(0, form_issue(Severity::Error, issue));
        }
        let awaiting = self.inbox.awaiting_custom_step.is_some();
        if awaiting {
            feedback.push(Line::raw("Waiting for the next question step…"));
        }
        let reserve = u16::from(!awaiting);
        let rows = feedback
            .len()
            .min(usize::from(detail.height.saturating_sub(reserve)));
        let strip = take_rows(&mut detail, rows as u16);
        draw_feedback_rows(frame, strip, &feedback);
        if awaiting {
            return;
        }
        let Some(form) = self.selected_form() else {
            frame.render_widget(Paragraph::new("No open requests"), detail);
            return;
        };
        let [prompt_area, answer_area] = if detail.height < 4 {
            let prompt_height = u16::from(detail.height > 1);
            let prompt = take_rows(&mut detail, prompt_height);
            [prompt, detail]
        } else {
            Layout::vertical([
                Constraint::Percentage(INBOX_PROMPT_HEIGHT_PERCENT),
                Constraint::Min(3),
            ])
            .areas(detail)
        };
        self.hit_rects.inbox_prompt = prompt_area;
        let asker = request
            .and_then(|request| {
                self.agents
                    .iter()
                    .find(|agent| agent.id == request.agent_id)
            })
            .map_or("?", |agent| agent.name.as_str());
        let mut detail_lines = vec![Line::styled(
            format!("From {}", safe_inline(asker)),
            theme::MUTED,
        )];
        detail_lines.extend(
            form.message
                .lines()
                .map(|l| Line::from(l.to_owned()).bold()),
        );
        if let Some(hint) = &form.hint {
            detail_lines.extend(
                hint.lines()
                    .map(|l| Line::styled(l.to_owned(), theme::MUTED)),
            );
        }
        let prompt_rows: Vec<_> = detail_lines
            .into_iter()
            .flat_map(|line| demi_render::wrap::wrap_line(line, prompt_area.width as usize))
            .collect();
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
        if form.is_text {
            let active = self.input_owner() == InputOwner::Pane;
            if let Some(cursor) =
                editor::draw_inline(&mut self.inbox.editor, answer_area, frame.buffer_mut())
                && active
            {
                frame.set_cursor_position(cursor);
            }
        } else {
            let mut lines = Vec::new();
            let mut selected_row = 0;
            for (i, choice) in form.choices.iter().enumerate() {
                let selected = i == self.inbox.choice_index;
                if selected {
                    selected_row = lines.len();
                }
                let style = if selected {
                    theme::ATTENTION_BOLD
                } else {
                    Style::default()
                };
                let mark = if selected { theme::SELECTED_GLYPH } else { " " };
                lines.extend(demi_render::wrap::wrap_line(
                    Line::styled(format!("{mark} {}. {}", i + 1, choice.label), style),
                    answer_area.width as usize,
                ));
                if let Some(description) = &choice.description {
                    lines.extend(demi_render::wrap::wrap_line(
                        Line::styled(description.clone(), theme::MUTED),
                        answer_area.width as usize,
                    ));
                }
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
            self.inbox.selection_hidden = self.inbox.browse_choices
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
    }
}

#[derive(Clone, Debug)]
pub(super) struct Choice {
    pub(super) value: Value,
    pub(super) label: String,
    pub(super) description: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct RequestForm {
    pub(super) message: String,
    pub(super) hint: Option<String>,
    pub(super) choices: Vec<Choice>,
    pub(super) initial_text: Option<String>,
    pub(super) is_text: bool,
    pub(super) boolean: bool,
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
        match &request.body {
            RequestBody::Permission(permission) => {
                let wire = serde_json::to_value(permission).unwrap_or_default();
                let choices = wire["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|o| Choice {
                        value: o["optionId"].clone(),
                        label: o["name"].as_str().unwrap_or("permission").to_owned(),
                        description: Some(o["kind"].as_str().unwrap_or_default().replace('_', " ")),
                    })
                    .collect();
                RequestForm {
                    message: request_message(request),
                    hint: (!wire["toolCall"]["rawInput"].is_null())
                        .then(|| wire["toolCall"]["rawInput"].to_string()),
                    choices,
                    initial_text: None,
                    is_text: false,
                    boolean: false,
                    custom_choice: None,
                    is_custom_input: false,
                }
            }
            RequestBody::Elicitation(elicitation) => {
                let wire = serde_json::to_value(elicitation).unwrap_or_default();
                let schema = &wire["requestedSchema"];
                let property = &schema["properties"]["answer"];
                let mut choices = Vec::new();
                let mut initial_text = None;
                let mut is_text = false;
                let mut boolean = false;
                if let Some(values) = property["enum"].as_array() {
                    choices = values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|value| Choice {
                            value: json!(value),
                            label: value.into(),
                            description: None,
                        })
                        .collect();
                } else if let Some(values) = property["oneOf"].as_array() {
                    choices = values
                        .iter()
                        .map(|v| Choice {
                            value: v["const"].clone(),
                            label: v["title"].as_str().unwrap_or("Option").to_owned(),
                            description: v["description"].as_str().map(str::to_owned),
                        })
                        .collect();
                } else if property["type"] == "boolean" {
                    boolean = true;
                    choices = vec![
                        Choice {
                            value: json!(true),
                            label: "Yes".into(),
                            description: None,
                        },
                        Choice {
                            value: json!(false),
                            label: "No".into(),
                            description: None,
                        },
                    ];
                } else if property["type"] == "string" {
                    is_text = true;
                    initial_text = property["default"].as_str().map(str::to_owned);
                }
                let meta = request_meta(request);
                let custom_choice = meta
                    .custom_answer_option
                    .and_then(|option| choices.iter().position(|choice| choice.value == option));
                RequestForm {
                    message: request_message(request),
                    hint: property["description"].as_str().map(str::to_owned),
                    choices,
                    initial_text,
                    is_text,
                    boolean,
                    custom_choice,
                    is_custom_input: is_text && meta.continues_request.is_some(),
                }
            }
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
