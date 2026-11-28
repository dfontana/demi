use super::{
    App, ExternalEditorTarget, Focus, INBOX_DETAIL_WIDTH_PERCENT, INBOX_LIST_WIDTH_PERCENT,
    INBOX_PROMPT_HEIGHT_PERCENT, scroll_into_view,
};
use crate::editor::{self, Editor, Outcome};
use crate::worker::{Work, Worker};
use crossterm::event::KeyCode as CrosstermKeyCode;
use crossterm::event::{KeyEvent, KeyModifiers};
use demi_protocol::interaction::{InteractionRequest, InteractionResponse, RequestBody};
use demi_protocol::meta::DemiMeta;
use demi_render::theme;
use ratatui::layout::{Constraint, Layout, Rect};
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
        self.inbox.detail_open = false;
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
        self.inbox.awaiting_custom_step = None;
        if self.inbox.requests.is_empty() {
            return;
        }
        let n = self.inbox.requests.len();
        self.inbox.index = if step < 0 {
            (self.inbox.index + n - 1) % n
        } else {
            (self.inbox.index + 1) % n
        };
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
        self.inbox.free_scroll = false;
        self.inbox.revision += 1;
        self.inbox.choice_index = 0;
        self.inbox.choice_scroll = 0;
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
        if self.hit_rects.narrow && !self.inbox.detail_open {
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

    /// Esc outside a custom input closes narrow detail or leaves the inbox.
    fn inbox_escape(&mut self) {
        self.inbox.awaiting_custom_step = None;
        if self.hit_rects.narrow && self.inbox.detail_open {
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
            CrosstermKeyCode::Enter if !self.inbox.requests.is_empty() => {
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
        if key.code == CrosstermKeyCode::Esc
            && self
                .selected_form()
                .is_some_and(|form| form.is_custom_input)
        {
            self.answer_inbox(true);
            return;
        }
        let text_form = self.inbox_editor_active();
        if self.hit_rects.narrow
            && self.inbox.detail_open
            && key.code == CrosstermKeyCode::Esc
            && (!text_form || !self.inbox.editor.is_inserting())
        {
            self.inbox_common_key(key);
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == CrosstermKeyCode::Char('x')
        {
            self.answer_inbox(true);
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
                self.inbox.revision += 1;
            }
            match outcome {
                Outcome::Submit(_) => self.answer_inbox(false),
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
            CrosstermKeyCode::Char('x') => self.answer_inbox(true),
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                if !form.choices.is_empty() {
                    self.inbox.choice_index = (self.inbox.choice_index + 1) % form.choices.len();
                }
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => {
                if !form.choices.is_empty() {
                    self.inbox.choice_index =
                        (self.inbox.choice_index + form.choices.len() - 1) % form.choices.len();
                }
            }
            CrosstermKeyCode::Char('y') if form.boolean => {
                self.inbox.choice_index = 0;
                self.answer_inbox(false);
            }
            CrosstermKeyCode::Char('n') if form.boolean => {
                self.inbox.choice_index = 1;
                self.answer_inbox(false);
            }
            CrosstermKeyCode::Enter => self.answer_inbox(false),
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
        let Some(form) = self
            .selected_form()
            .filter(|form| cancel || form.is_text || !form.choices.is_empty())
        else {
            self.set_status("This request kind is not supported here; cancel with x".into());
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
                let request_id = request.id.clone();
                let agent_id = request.agent_id.clone();
                let expects_successor = if form.is_custom_input {
                    cancel || self.inbox.editor.text().trim().is_empty()
                } else {
                    !cancel && form.custom_choice == Some(self.inbox.choice_index)
                };
                if self.queue(Work::Respond {
                    id: request_id.clone(),
                    response,
                    revision: self.inbox.revision,
                }) && expects_successor
                {
                    self.inbox.awaiting_custom_step = Some((agent_id, request_id));
                }
            }
            Err(error) => self.set_status(format!("Cannot encode inbox response: {error}")),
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
        self.inbox.awaiting_custom_step.is_none()
            && self.selected_form().is_some_and(|form| form.is_text)
    }

    pub(super) fn draw_inbox(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let narrow = self.hit_rects.narrow;
        let narrow_detail = narrow && self.inbox.detail_open;
        let total = self.inbox.requests.len();
        let position = self.inbox.index.saturating_add(1).min(total);
        let title = match (narrow, narrow_detail) {
            (true, false) => {
                format!(" Inbox {position}/{total} · j/k select · Enter open · Esc back ")
            }
            (true, true) => {
                let back = if self.inbox.awaiting_custom_step.is_none()
                    && self
                        .selected_form()
                        .is_some_and(|form| form.is_custom_input)
                {
                    "choices"
                } else {
                    "list"
                };
                format!(" Request {position}/{total} · Esc {back} ")
            }
            (false, _) => {
                format!(" Inbox {position}/{total} · alt+←/→ request · ctrl+x cancel · esc back ")
            }
        };
        let outer = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(theme::ATTENTION);
        let inner = outer.inner(area);
        frame.render_widget(outer, area);
        let parts = if narrow_detail {
            Layout::vertical([Constraint::Length(0), Constraint::Min(1)]).split(inner)
        } else if narrow {
            Layout::vertical([Constraint::Min(1), Constraint::Length(0)]).split(inner)
        } else {
            Layout::horizontal([
                Constraint::Percentage(INBOX_LIST_WIDTH_PERCENT),
                Constraint::Percentage(INBOX_DETAIL_WIDTH_PERCENT),
            ])
            .split(inner)
        };
        let list_block = if narrow {
            Block::default()
        } else {
            Block::bordered().title(" Requests ")
        };
        self.hit_rects.inbox_list_rect = if narrow_detail {
            Rect::default()
        } else if narrow {
            inner
        } else {
            list_block.inner(parts[0])
        };
        let detail_block = if narrow {
            Block::default()
        } else {
            Block::bordered().title(" Request ")
        };
        let detail = if narrow {
            parts[1]
        } else {
            detail_block.inner(parts[1])
        };
        if !narrow {
            frame.render_widget(detail_block, parts[1]);
        }

        let list_height = self.hit_rects.inbox_list_rect.height as usize;
        let max_scroll = self.inbox.requests.len().saturating_sub(list_height);
        self.inbox.scroll = self.inbox.scroll.min(max_scroll);
        if !self.inbox.free_scroll && list_height > 0 {
            scroll_into_view(&mut self.inbox.scroll, self.inbox.index, list_height);
        }
        let list_items = self
            .inbox
            .requests
            .iter()
            .enumerate()
            .skip(self.inbox.scroll)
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
        if !narrow_detail {
            frame.render_widget(List::new(list_items).block(list_block), parts[0]);
        }
        if narrow && !self.inbox.detail_open {
            return;
        }
        if self.inbox.awaiting_custom_step.is_some() {
            frame.render_widget(
                Paragraph::new("Waiting for the next question step…"),
                detail,
            );
            return;
        }
        let Some(form) = self.selected_form() else {
            frame.render_widget(Paragraph::new("No open requests"), detail);
            return;
        };
        let content = Layout::vertical([
            Constraint::Percentage(INBOX_PROMPT_HEIGHT_PERCENT),
            Constraint::Length(1),
            Constraint::Min(3),
        ])
        .split(detail);
        let mut detail_lines: Vec<_> = Vec::new();
        if narrow_detail {
            let asker = self
                .inbox
                .requests
                .get(self.inbox.index)
                .and_then(|request| {
                    self.agents
                        .iter()
                        .find(|agent| agent.id == request.agent_id)
                })
                .map_or("?", |agent| agent.name.as_str());
            detail_lines.push(Line::styled(format!("From {asker}"), theme::MUTED));
        }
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
        detail_lines.push(Line::styled("PgUp/PgDn scroll prompt", theme::MUTED));
        let prompt_rows: Vec<_> = detail_lines
            .into_iter()
            .flat_map(|line| demi_render::wrap::wrap_line(line, content[0].width as usize))
            .collect();
        let max_scroll = prompt_rows
            .len()
            .saturating_sub(content[0].height as usize)
            .min(u16::MAX as usize) as u16;
        self.inbox.prompt_scroll = self.inbox.prompt_scroll.min(max_scroll);
        frame.render_widget(
            Paragraph::new(
                prompt_rows
                    .into_iter()
                    .skip(self.inbox.prompt_scroll as usize)
                    .take(content[0].height as usize)
                    .collect::<Vec<_>>(),
            ),
            content[0],
        );
        // How to answer this form; ctrl+x cancels every kind (the status
        // stays in the footer).
        let hint = if form.is_custom_input {
            "enter submit · esc choices"
        } else if form.is_text {
            "enter submit · ctrl+x cancel"
        } else {
            "j/k choose · enter answer · ctrl+x cancel"
        };
        frame.render_widget(Paragraph::new(hint).style(theme::MUTED), content[1]);
        if form.is_text {
            self.inbox
                .editor
                .set_viewport_width(editor::content_width(content[2].width));
            if let Some(cursor) = editor::draw(
                &self.inbox.editor,
                content[2],
                frame.buffer_mut(),
                theme::ATTENTION,
            ) {
                frame.set_cursor_position(cursor);
            }
        } else {
            let choices_area = content[2];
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
                    choices_area.width as usize,
                ));
                if let Some(description) = &choice.description {
                    lines.extend(demi_render::wrap::wrap_line(
                        Line::styled(description.clone(), theme::MUTED),
                        choices_area.width as usize,
                    ));
                }
            }
            let height = choices_area.height as usize;
            scroll_into_view(&mut self.inbox.choice_scroll, selected_row, height);
            frame.render_widget(
                Paragraph::new(
                    lines
                        .into_iter()
                        .skip(self.inbox.choice_scroll)
                        .take(height)
                        .collect::<Vec<_>>(),
                ),
                choices_area,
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
