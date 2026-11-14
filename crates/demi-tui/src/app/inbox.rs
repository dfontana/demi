use super::*;

impl App {
    pub(super) fn open_inbox(&mut self) {
        self.prior_focus = self.focus;
        self.focus = Focus::Inbox;
        self.inbox.inbox_detail_open = false;
        self.clamp_inbox();
    }

    pub(super) fn clamp_inbox(&mut self) {
        self.inbox.inbox_index = self
            .inbox
            .inbox_request
            .as_ref()
            .and_then(|id| self.inbox.requests.iter().position(|r| &r.id == id))
            .unwrap_or(0);
        let identity = self
            .inbox
            .requests
            .get(self.inbox.inbox_index)
            .map(|r| r.id.clone());
        if identity != self.inbox.inbox_request {
            self.reset_inbox_editor();
        }
        self.inbox.choice_index = self.selected_form().map_or(0, |form| {
            self.inbox
                .choice_index
                .min(form.choices.len().saturating_sub(1))
        });
    }

    pub(super) fn change_request(&mut self, step: isize) {
        if self.inbox.requests.is_empty() {
            return;
        }
        let n = self.inbox.requests.len();
        self.inbox.inbox_index = if step < 0 {
            (self.inbox.inbox_index + n - 1) % n
        } else {
            (self.inbox.inbox_index + 1) % n
        };
        self.inbox.choice_index = 0;
        self.reset_inbox_editor();
    }

    pub(super) fn reset_inbox_editor(&mut self) {
        self.inbox.inbox_request = self
            .inbox
            .requests
            .get(self.inbox.inbox_index)
            .map(|r| r.id.clone());
        self.inbox.inbox_free_scroll = false;
        self.inbox.inbox_revision += 1;
        self.inbox.choice_index = 0;
        self.inbox.choice_scroll = 0;
        self.inbox.prompt_scroll = 0;
        self.inbox.inbox_editor = self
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
            return;
        }
        if self.hit_rects.narrow && !self.inbox.inbox_detail_open {
            self.inbox_list_key(key);
        } else {
            self.inbox_detail_key(key, worker);
        }
    }

    /// Request navigation and host keys, only after the caller's precedence
    /// checks preserve the text editor's handling of Esc and ?.
    fn inbox_common_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            CrosstermKeyCode::Left if key.modifiers.contains(KeyModifiers::ALT) => {
                self.change_request(-1);
            }
            CrosstermKeyCode::Right if key.modifiers.contains(KeyModifiers::ALT) => {
                self.change_request(1);
            }
            CrosstermKeyCode::Esc => {
                if self.hit_rects.narrow && self.inbox.inbox_detail_open {
                    self.inbox.inbox_detail_open = false;
                } else {
                    self.focus = self.prior_focus;
                }
            }
            CrosstermKeyCode::Char('?') => self.popup.help = true,
            _ => return false,
        }
        true
    }

    fn inbox_list_key(&mut self, key: KeyEvent) {
        if self.inbox_common_key(key) {
            return;
        }
        match key.code {
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => self.change_request(-1),
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => self.change_request(1),
            CrosstermKeyCode::Enter if !self.inbox.requests.is_empty() => {
                self.inbox.inbox_detail_open = true;
            }
            _ => {}
        }
    }

    fn inbox_detail_key(&mut self, key: KeyEvent, worker: Option<&Worker>) {
        if self.hit_rects.narrow
            && self.inbox.inbox_detail_open
            && key.code == CrosstermKeyCode::Esc
            && (!self.inbox_editor_active() || !self.inbox.inbox_editor.is_inserting())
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
            self.inbox.prompt_scroll = self.inbox.prompt_scroll.saturating_add(3);
            return;
        }
        if key.code == CrosstermKeyCode::PageUp {
            self.inbox.prompt_scroll = self.inbox.prompt_scroll.saturating_sub(3);
            return;
        }
        let text_form = self.inbox_editor_active();
        if matches!(key.code, CrosstermKeyCode::Left | CrosstermKeyCode::Right)
            && self.inbox_common_key(key)
        {
            return;
        }
        if !text_form && key.code == CrosstermKeyCode::Char('[') {
            self.change_request(-1);
            return;
        }
        if !text_form && key.code == CrosstermKeyCode::Char(']') {
            self.change_request(1);
            return;
        }
        if !text_form && self.shared_key(key) {
            return;
        }
        let Some(form) = self.selected_form() else {
            self.inbox_common_key(key);
            return;
        };

        if self.inbox_editor_active() {
            let Some(editor_key) = editor_key(key) else {
                return;
            };
            let before = self.inbox.inbox_editor.text();
            let outcome = self.inbox.inbox_editor.handle_key(editor_key);
            if before != self.inbox.inbox_editor.text() {
                self.inbox.inbox_revision += 1;
            }
            match outcome {
                Outcome::Submit(_) => self.answer_inbox(false),
                Outcome::Escape => {
                    if self.hit_rects.narrow && self.inbox.inbox_detail_open {
                        self.inbox.inbox_detail_open = false;
                    } else {
                        self.focus = self.prior_focus;
                    }
                }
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
        let Some(request) = self.inbox.requests.get(self.inbox.inbox_index) else {
            return;
        };
        let Some(form) = self.selected_form() else {
            self.set_status("This request kind is not supported here; cancel with x".into());
            return;
        };
        if !cancel && !form.is_text && form.choices.is_empty() {
            self.set_status("This request kind is not supported here; cancel with x".into());
            return;
        }
        let answer = if form.is_text {
            json!(self.inbox.inbox_editor.text())
        } else {
            form.choices
                .get(self.inbox.choice_index)
                .map(|c| c.value.clone())
                .unwrap_or(Value::Null)
        };
        match response_for(request, answer, cancel) {
            Ok(response) => {
                let request_id = request.id.clone();
                self.queue(Work::Respond {
                    id: request_id,
                    response,
                    revision: self.inbox.inbox_revision,
                });
            }
            Err(error) => self.set_status(format!("Cannot encode inbox response: {error}")),
        }
    }

    pub(super) fn selected_form(&self) -> Option<Arc<RequestForm>> {
        self.inbox
            .requests
            .get(self.inbox.inbox_index)
            .map(|request| self.inbox.selected_form_cache.get(request))
    }

    pub(super) fn inbox_editor_active(&self) -> bool {
        self.selected_form().is_some_and(|form| form.is_text)
    }

    pub(super) fn draw_inbox(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let title = if self.hit_rects.narrow && !self.inbox.inbox_detail_open {
            format!(
                " Inbox {}/{} · j/k select · Enter open · Esc back ",
                self.inbox
                    .inbox_index
                    .saturating_add(1)
                    .min(self.inbox.requests.len()),
                self.inbox.requests.len()
            )
        } else if self.hit_rects.narrow {
            format!(
                " Request {}/{} · Esc list ",
                self.inbox
                    .inbox_index
                    .saturating_add(1)
                    .min(self.inbox.requests.len()),
                self.inbox.requests.len()
            )
        } else {
            format!(
                " Inbox {}/{} · alt+←/→ request · ctrl+x cancel · esc back ",
                self.inbox
                    .inbox_index
                    .saturating_add(1)
                    .min(self.inbox.requests.len()),
                self.inbox.requests.len()
            )
        };
        let outer = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(theme::ATTENTION);
        let inner = outer.inner(area);
        frame.render_widget(outer, area);
        let parts = if self.hit_rects.narrow && self.inbox.inbox_detail_open {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(0), Constraint::Min(1)])
                .split(inner)
        } else if self.hit_rects.narrow {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(0)])
                .split(inner)
        } else {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(INBOX_LIST_WIDTH_PERCENT),
                    Constraint::Percentage(INBOX_DETAIL_WIDTH_PERCENT),
                ])
                .split(inner)
        };
        let list_block = if self.hit_rects.narrow {
            Block::default()
        } else {
            Block::bordered().title(" Requests ")
        };
        self.hit_rects.inbox_list_rect = if self.hit_rects.narrow && self.inbox.inbox_detail_open {
            Rect::default()
        } else if self.hit_rects.narrow {
            inner
        } else {
            list_block.inner(parts[0])
        };
        let detail_block = if self.hit_rects.narrow {
            Block::default()
        } else {
            Block::bordered().title(" Request ")
        };
        let detail = if self.hit_rects.narrow {
            parts[1]
        } else {
            detail_block.inner(parts[1])
        };
        if !self.hit_rects.narrow {
            frame.render_widget(detail_block, parts[1]);
        }

        let list_height = self.hit_rects.inbox_list_rect.height as usize;
        let max_scroll = self.inbox.requests.len().saturating_sub(list_height);
        self.inbox.inbox_scroll = self.inbox.inbox_scroll.min(max_scroll);
        if !self.inbox.inbox_free_scroll && list_height > 0 {
            scroll_into_view(
                &mut self.inbox.inbox_scroll,
                self.inbox.inbox_index,
                list_height,
            );
        }
        let list_items = self
            .inbox
            .requests
            .iter()
            .enumerate()
            .skip(self.inbox.inbox_scroll)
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
                let style = if i == self.inbox.inbox_index {
                    theme::HIGHLIGHT
                } else {
                    Style::default()
                };
                ListItem::new(line.style(style))
            })
            .collect::<Vec<_>>();
        if !self.hit_rects.narrow || !self.inbox.inbox_detail_open {
            frame.render_widget(List::new(list_items).block(list_block), parts[0]);
        }
        if self.hit_rects.narrow && !self.inbox.inbox_detail_open {
            return;
        }
        let Some(form) = self.selected_form() else {
            frame.render_widget(Paragraph::new("No open requests"), detail);
            return;
        };
        let content = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(INBOX_PROMPT_HEIGHT_PERCENT),
                Constraint::Length(1),
                Constraint::Min(3),
            ])
            .split(detail);
        let mut detail_lines: Vec<_> = Vec::new();
        if self.hit_rects.narrow && self.inbox.inbox_detail_open {
            let asker = self
                .inbox
                .requests
                .get(self.inbox.inbox_index)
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
        let hint = if form.is_text {
            "enter submit · ctrl+x cancel"
        } else {
            "j/k choose · enter answer · ctrl+x cancel"
        };
        frame.render_widget(Paragraph::new(hint).style(theme::MUTED), content[1]);
        if form.is_text {
            self.inbox
                .inbox_editor
                .set_viewport_width(EditorView::content_width(content[2].width));
            let editor = EditorView {
                editor: &self.inbox.inbox_editor,
                styles: editor_styles(theme::ATTENTION),
            };
            if let Some(cursor) = editor.render_with_cursor(content[2], frame.buffer_mut()) {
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
            if height == 0 {
                self.inbox.choice_scroll = selected_row + 1;
            } else {
                scroll_into_view(&mut self.inbox.choice_scroll, selected_row, height);
            }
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

/// Lazily materializes only the selected request's form. The whole request is
/// the key: IDs can remain stable while an authoritative snapshot changes it.
#[derive(Default)]
pub(super) struct SelectedFormCache {
    pub(super) entry: RefCell<Option<SelectedFormCacheEntry>>,
    #[cfg(test)]
    pub(super) conversions: Cell<usize>,
}

pub(super) struct SelectedFormCacheEntry {
    request: InteractionRequest,
    form: Arc<RequestForm>,
}

impl SelectedFormCache {
    pub(super) fn get(&self, request: &InteractionRequest) -> Arc<RequestForm> {
        let mut entry = self.entry.borrow_mut();
        if let Some(cached) = entry.as_ref().filter(|cached| &cached.request == request) {
            return Arc::clone(&cached.form);
        }

        let form = Arc::new(RequestForm::from_request(request));
        *entry = Some(SelectedFormCacheEntry {
            request: request.clone(),
            form: Arc::clone(&form),
        });
        #[cfg(test)]
        self.conversions.set(self.conversions.get() + 1);
        form
    }

    pub(super) fn clear(&self) {
        self.entry.borrow_mut().take();
    }

    pub(super) fn evict_request(&self, request_id: &RequestId) {
        let mut entry = self.entry.borrow_mut();
        if entry
            .as_ref()
            .is_some_and(|cached| &cached.request.id == request_id)
        {
            entry.take();
        }
    }

    pub(super) fn evict_agent(&self, agent_id: &AgentId) {
        let mut entry = self.entry.borrow_mut();
        if entry
            .as_ref()
            .is_some_and(|cached| &cached.request.agent_id == agent_id)
        {
            entry.take();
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
                    message: format!(
                        "Allow {}?",
                        wire["toolCall"]["title"]
                            .as_str()
                            .unwrap_or("tool operation")
                    ),
                    hint: (!wire["toolCall"]["rawInput"].is_null())
                        .then(|| wire["toolCall"]["rawInput"].to_string()),
                    choices,
                    initial_text: None,
                    is_text: false,
                    boolean: false,
                }
            }
            RequestBody::Elicitation(elicitation) => {
                let wire = serde_json::to_value(elicitation).unwrap_or_default();
                let message = wire["message"]
                    .as_str()
                    .unwrap_or("Input requested")
                    .to_owned();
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
                RequestForm {
                    message,
                    hint: property["description"].as_str().map(str::to_owned),
                    choices,
                    initial_text,
                    is_text,
                    boolean,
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
