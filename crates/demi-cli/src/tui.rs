use std::{
    collections::{HashSet, VecDeque},
    io,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use crossterm::{
    event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use demi_core::{
    Agent, AgentId, AgentState, Provider, Runtime, RuntimeConfig, Snapshot, Store,
    client::{Client, ClientCommand as Command, Cursor, MAX_EVENT_BATCH},
};
use demi_workspace::{
    file_edit::model::FileWriteProposalHost, host::NativeReadHost,
    process::NativeProcessProposalHost,
};
use futures_util::StreamExt;
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, Paragraph, Wrap},
};
use tokio::time::interval;
use uuid::Uuid;

const ROOT_NAME: &str = "Demi";
const MAX_INPUT_BYTES: usize = 64 * 1024;
const TRANSCRIPT_PAGE_SIZE: u16 = 8;
const STARTUP_STATUS: &str = "Tab selects · Enter sends · PgUp/PgDn scroll · /code TEXT · /fanout N TEXT · /spawn NAME PROMPT · /steer TEXT · /cancel · /retry · /root · /help · /quit";

pub async fn run(
    store: Store,
    provider: Arc<dyn Provider>,
    host: Option<Arc<NativeReadHost>>,
    proposal_host: Option<Arc<FileWriteProposalHost>>,
    process_host: Option<Arc<NativeProcessProposalHost>>,
) -> Result<()> {
    let runtime =
        start_runtime_with_process(store.clone(), provider, host, proposal_host, process_host)
            .await?;

    let frontend = run_frontend(store).await;
    let shutdown = runtime
        .shutdown()
        .await
        .context("shutting down scripted runtime");
    combine_frontend_and_shutdown(frontend, shutdown)
}

pub(super) async fn start_runtime_with_process(
    store: Store,
    provider: Arc<dyn Provider>,
    read: Option<Arc<NativeReadHost>>,
    write: Option<Arc<FileWriteProposalHost>>,
    process: Option<Arc<NativeProcessProposalHost>>,
) -> Result<Runtime> {
    if let Some(process) = process {
        Runtime::start_with_process_proposals(
            store,
            provider,
            RuntimeConfig::default(),
            read.map(|host| host as Arc<dyn demi_core::native::NativeToolHost>),
            write.map(|host| host as Arc<dyn demi_core::WriteProposalHost>),
            process,
        )
        .await
        .map_err(|_| anyhow!("runtime startup unavailable"))
    } else {
        start_runtime(store, provider, read, write).await
    }
}

// Shared by the real terminal entrypoint and offline startup tests. Only explicit,
// already reconstructed selections enable reads/proposals. No branch installs a writer.
pub(super) async fn start_runtime(
    store: Store,
    provider: Arc<dyn Provider>,
    host: Option<Arc<NativeReadHost>>,
    proposal_host: Option<Arc<FileWriteProposalHost>>,
) -> Result<Runtime> {
    match (host, proposal_host) {
        (Some(host), Some(proposals)) => {
            Runtime::start_with_tools_and_write_proposals(
                store,
                provider,
                RuntimeConfig::default(),
                host,
                proposals,
            )
            .await
        }
        (Some(host), None) => {
            Runtime::start_with_tools(store, provider, RuntimeConfig::default(), host).await
        }
        (None, Some(proposals)) => {
            Runtime::start_with_write_proposals(
                store,
                provider,
                RuntimeConfig::default(),
                proposals,
            )
            .await
        }
        (None, None) => Runtime::start(store, provider, RuntimeConfig::default()).await,
    }
    .map_err(|_| anyhow!("runtime startup unavailable"))
}

fn combine_frontend_and_shutdown(frontend: Result<()>, shutdown: Result<()>) -> Result<()> {
    match (frontend, shutdown) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(frontend), Ok(())) => Err(frontend),
        (Ok(()), Err(shutdown)) => Err(shutdown),
        (Err(frontend), Err(shutdown)) => {
            Err(frontend.context(format!("runtime shutdown also failed: {shutdown:#}")))
        }
    }
}

async fn run_frontend(store: Store) -> Result<()> {
    let owner = store.local_client();
    let root_id = find_or_create_root(&owner).await?;
    let client = owner.for_root(&root_id).await?;
    let mut app = App::new(root_id.clone());
    app.refresh(&client).await?;

    // Register synchronously before entering raw mode or drawing the first frame.
    // An async fn would register only on its first poll, leaving a SIGTERM race.
    let shutdown = shutdown_signal()?;
    tokio::pin!(shutdown);
    // The guard is installed immediately after raw mode is enabled. Its Drop runs
    // on normal return, errors, and unwinding panics, restoring the user's terminal.
    let mut session = TerminalSession::enter()?;
    let mut events = EventStream::new();
    let mut refresh = interval(Duration::from_millis(200));
    let mut quit = false;

    while !quit {
        session
            .terminal
            .draw(|frame| render(frame, &mut app))
            .context("drawing terminal UI")?;

        tokio::select! {
            signal = &mut shutdown => {
                signal?;
                break;
            }
            _ = refresh.tick() => {
                if let Err(error) = app.refresh_events(&client).await {
                    app.set_error(format!("refresh failed: {error:#}"));
                }
            }
            event = events.next() => {
                match event {
                    Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                        quit = handle_key(key, &mut app, &client).await?;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(error).context("reading terminal input"),
                    None => break,
                }
            }
        }
    }
    Ok(())
}

pub(super) fn shutdown_signal() -> Result<impl std::future::Future<Output = Result<()>>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
        Ok(())
    })
}

async fn find_or_create_root(store: &Client) -> Result<AgentId> {
    if let Some(root) = store.agents().await?.into_iter().find(|agent| {
        agent.parent_id.is_none() && agent.name == ROOT_NAME && agent.state != AgentState::Cancelled
    }) {
        return Ok(root.id);
    }

    let receipt = store
        .submit(
            &Uuid::new_v4().to_string(),
            Command::CreateRoot {
                name: ROOT_NAME.to_owned(),
            },
        )
        .await?;
    Ok(receipt.agent_id)
}

async fn handle_key(key: KeyEvent, app: &mut App, store: &Client) -> Result<bool> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Ok(true);
    }

    match key.code {
        KeyCode::Tab | KeyCode::BackTab => {
            app.cycle_selection(key.code == KeyCode::BackTab);
            refresh_after_navigation(app, store).await;
        }
        KeyCode::Down => {
            app.cycle_selection(false);
            refresh_after_navigation(app, store).await;
        }
        KeyCode::Up => {
            app.cycle_selection(true);
            refresh_after_navigation(app, store).await;
        }
        KeyCode::PageDown => app.scroll_transcript_down(),
        KeyCode::PageUp => app.scroll_transcript_up(),
        KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.transcript_follow = false;
            app.transcript_scroll = 0;
        }
        KeyCode::End => app.transcript_follow = true,
        KeyCode::Enter => return submit_input(app, store).await,
        KeyCode::Backspace => {
            // String::pop removes one Unicode scalar value, never half a UTF-8 sequence.
            app.input.pop();
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => app.input.clear(),
        KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.push_input(character);
        }
        _ => {}
    }
    Ok(false)
}

async fn refresh_after_navigation(app: &mut App, store: &Client) {
    if let Err(error) = app.refresh(store).await {
        app.set_error(format!("refresh failed: {error:#}"));
    }
}

async fn submit_input(app: &mut App, store: &Client) -> Result<bool> {
    if app.input.trim().is_empty() {
        app.input.clear();
        return Ok(false);
    }
    let input = app.input.clone();
    let action = match parse_command(&input) {
        Ok(action) => action,
        Err(error) => {
            app.set_error(error);
            return Ok(false);
        }
    };

    match action {
        InputAction::Quit => return Ok(true),
        InputAction::Help => {
            app.input.clear();
            app.set_status("Commands: /code TEXT, /fanout N TEXT, /spawn NAME PROMPT, /steer TEXT, /cancel, /retry (may duplicate provider cost), /root, /quit. Plain text sends to the viewed agent.".to_owned());
        }
        InputAction::Root => {
            app.input.clear();
            app.selected_id = app.root_id.clone();
            app.transcript_follow = true;
            app.transcript_scroll = 0;
            app.set_status("Viewing the root agent; the root remains available while another agent is selected.".to_owned());
        }
        action => {
            let target_id = app.selected_id.clone();
            let command = match &action {
                InputAction::Send(text) => Command::Send {
                    target_id: target_id.clone(),
                    text: text.clone(),
                },
                InputAction::Spawn { name, prompt } => Command::Spawn {
                    parent_id: target_id.clone(),
                    name: name.clone(),
                    prompt: prompt.clone(),
                },
                InputAction::Code { text, fanout } => Command::SubmitTask {
                    root_id: app.root_id.clone(),
                    text: text.clone(),
                    kind: demi_core::TaskKind::Coding,
                    fanout: *fanout,
                },
                InputAction::Steer(text) => Command::Steer {
                    target_id: target_id.clone(),
                    text: text.clone(),
                },
                InputAction::Cancel => Command::Cancel {
                    target_id: target_id.clone(),
                },
                InputAction::Retry => Command::Retry {
                    target_id: target_id.clone(),
                },
                InputAction::Root | InputAction::Help | InputAction::Quit => unreachable!(),
            };
            match store.submit(&Uuid::new_v4().to_string(), command).await {
                Ok(receipt) => {
                    app.input.clear();
                    match action {
                        InputAction::Spawn { .. } => {
                            app.selected_id = receipt.agent_id.clone();
                            app.transcript_follow = true;
                            app.transcript_scroll = 0;
                            app.set_status(format!(
                                "Spawned agent {} from {}.",
                                receipt.agent_id, target_id
                            ));
                        }
                        InputAction::Code { .. } => {
                            app.selected_id = app.root_id.clone();
                            app.set_status(
                                "Coding task delegated before root model work.".to_owned(),
                            )
                        }
                        InputAction::Send(_) => {
                            app.set_status(format!("Message sent to {}.", target_id))
                        }
                        InputAction::Steer(_) => {
                            app.set_status(format!("Steer queued for {}.", target_id))
                        }
                        InputAction::Cancel => {
                            app.set_status(format!("Cancellation requested for {}.", target_id))
                        }
                        InputAction::Retry => app.set_status(format!(
                            "Retry requested for {}. This may duplicate provider cost.",
                            target_id
                        )),
                        InputAction::Root | InputAction::Help | InputAction::Quit => unreachable!(),
                    }
                }
                Err(error) => {
                    app.set_error(format!("command failed: {error:#}"));
                    return Ok(false);
                }
            }
        }
    }

    if let Err(error) = app.refresh(store).await {
        app.set_error(format!("refresh failed: {error:#}"));
    }
    Ok(false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InputAction {
    Send(String),
    Spawn { name: String, prompt: String },
    Code { text: String, fanout: u8 },
    Steer(String),
    Cancel,
    Retry,
    Root,
    Quit,
    Help,
}

fn parse_command(input: &str) -> std::result::Result<InputAction, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Nothing to send.".to_owned());
    }
    if !trimmed.starts_with('/') {
        return Ok(InputAction::Send(input.to_owned()));
    }

    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let command = parts.next().unwrap_or_default();
    let rest = parts.next().unwrap_or_default().trim();
    match command {
        "/spawn" => {
            let mut args = rest.splitn(2, char::is_whitespace);
            let name = args.next().unwrap_or_default();
            let prompt = args.next().unwrap_or_default().trim();
            if name.is_empty() || prompt.is_empty() {
                Err("Usage: /spawn NAME PROMPT".to_owned())
            } else {
                Ok(InputAction::Spawn {
                    name: name.to_owned(),
                    prompt: prompt.to_owned(),
                })
            }
        }
        "/code" if !rest.is_empty() => Ok(InputAction::Code {
            text: rest.to_owned(),
            fanout: 0,
        }),
        "/code" => Err("Usage: /code TEXT".to_owned()),
        "/fanout" => {
            let mut args = rest.splitn(2, char::is_whitespace);
            let count = args
                .next()
                .unwrap_or_default()
                .parse::<u8>()
                .map_err(|_| "Usage: /fanout N TEXT (N=1..8)".to_owned())?;
            let text = args.next().unwrap_or_default().trim();
            if !(1..=8).contains(&count) || text.is_empty() {
                Err("Usage: /fanout N TEXT (N=1..8)".to_owned())
            } else {
                Ok(InputAction::Code {
                    text: text.to_owned(),
                    fanout: count,
                })
            }
        }
        "/steer" if !rest.is_empty() => Ok(InputAction::Steer(rest.to_owned())),
        "/steer" => Err("Usage: /steer TEXT".to_owned()),
        "/cancel" if rest.is_empty() => Ok(InputAction::Cancel),
        "/retry" if rest.is_empty() => Ok(InputAction::Retry),
        "/root" if rest.is_empty() => Ok(InputAction::Root),
        "/quit" if rest.is_empty() => Ok(InputAction::Quit),
        "/help" if rest.is_empty() => Ok(InputAction::Help),
        "/cancel" | "/retry" | "/root" | "/quit" | "/help" => {
            Err(format!("{command} takes no arguments."))
        }
        _ => Err(format!("Unknown command: {command}. Type /help for help.")),
    }
}

struct App {
    root_id: AgentId,
    selected_id: AgentId,
    agents: Vec<Agent>,
    snapshot: Option<Snapshot>,
    cursor: Cursor,
    input: String,
    status: String,
    status_error: bool,
    transcript_scroll: u16,
    transcript_max_scroll: u16,
    transcript_follow: bool,
    agent_list_state: ratatui::widgets::ListState,
}

impl App {
    fn new(root_id: AgentId) -> Self {
        Self {
            selected_id: root_id.clone(),
            root_id,
            agents: Vec::new(),
            snapshot: None,
            cursor: Cursor(0),
            input: String::new(),
            status: STARTUP_STATUS.to_owned(),
            status_error: false,
            transcript_scroll: 0,
            transcript_max_scroll: 0,
            transcript_follow: true,
            agent_list_state: ratatui::widgets::ListState::default(),
        }
    }

    async fn refresh_events(&mut self, client: &Client) -> Result<()> {
        let batch = client.replay(self.cursor, MAX_EVENT_BATCH).await?;
        if batch.events.is_empty() {
            self.cursor = batch.cursor;
            Ok(())
        } else {
            // Refreshing a full atomic snapshot subsumes any remaining replay pages.
            self.refresh(client).await
        }
    }

    async fn refresh(&mut self, store: &Client) -> Result<()> {
        let view = store.snapshot(&self.selected_id).await?;
        self.agents = order_tree(&view.agents, &self.root_id);
        if self.agents.is_empty() {
            return Err(anyhow!("root agent {} no longer exists", self.root_id));
        }
        if !self.agents.iter().any(|agent| agent.id == self.selected_id) {
            self.selected_id = self.root_id.clone();
            self.transcript_follow = true;
            self.transcript_scroll = 0;
        }
        self.cursor = view.cursor;
        self.snapshot = Some(view.snapshot);
        self.sync_agent_list_selection();
        Ok(())
    }

    fn set_status(&mut self, status: String) {
        self.status = status;
        self.status_error = false;
    }

    fn set_error(&mut self, error: String) {
        self.status = error;
        self.status_error = true;
    }

    fn cycle_selection(&mut self, backwards: bool) {
        if self.agents.is_empty() {
            return;
        }
        let current = self
            .agents
            .iter()
            .position(|agent| agent.id == self.selected_id)
            .unwrap_or(0);
        let next = if backwards {
            (current + self.agents.len() - 1) % self.agents.len()
        } else {
            (current + 1) % self.agents.len()
        };
        self.selected_id = self.agents[next].id.clone();
        self.transcript_follow = true;
        self.transcript_scroll = 0;
        self.sync_agent_list_selection();
    }

    fn sync_agent_list_selection(&mut self) {
        let selected = self
            .agents
            .iter()
            .position(|agent| agent.id == self.selected_id);
        self.agent_list_state.select(selected);
    }

    fn push_input(&mut self, character: char) {
        if self.input.len().saturating_add(character.len_utf8()) > MAX_INPUT_BYTES {
            self.set_error(format!("input is limited to {MAX_INPUT_BYTES} bytes"));
            return;
        }
        self.input.push(character);
    }

    fn scroll_transcript_up(&mut self) {
        self.transcript_follow = false;
        self.transcript_scroll = self.transcript_scroll.saturating_sub(TRANSCRIPT_PAGE_SIZE);
    }

    fn scroll_transcript_down(&mut self) {
        self.transcript_scroll = self
            .transcript_scroll
            .saturating_add(TRANSCRIPT_PAGE_SIZE)
            .min(self.transcript_max_scroll);
        self.transcript_follow = self.transcript_scroll >= self.transcript_max_scroll;
    }
}

fn order_tree(agents: &[Agent], root_id: &str) -> Vec<Agent> {
    let Some(root) = agents.iter().find(|agent| agent.id == root_id) else {
        return Vec::new();
    };
    let mut ordered = Vec::new();
    let mut queue = VecDeque::from([root.clone()]);
    let mut seen = HashSet::new();
    seen.insert(root.id.clone());
    while let Some(parent) = queue.pop_front() {
        ordered.push(parent.clone());
        for child in agents
            .iter()
            .filter(|agent| agent.parent_id.as_deref() == Some(parent.id.as_str()))
        {
            if seen.insert(child.id.clone()) {
                queue.push_back(child.clone());
            }
        }
    }
    ordered
}

fn agent_depth(agent: &Agent, agents: &[Agent]) -> usize {
    let mut depth = 0;
    let mut parent_id = agent.parent_id.as_deref();
    for _ in 0..agents.len() {
        let Some(id) = parent_id else { break };
        depth += 1;
        parent_id = agents
            .iter()
            .find(|candidate| candidate.id == id)
            .and_then(|parent| parent.parent_id.as_deref());
    }
    depth
}

fn render(frame: &mut Frame<'_>, app: &mut App) {
    let regions = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(5),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(frame.area());
    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(28), Constraint::Percentage(72)])
        .split(regions[0]);

    let agent_items: Vec<ListItem<'_>> = app
        .agents
        .iter()
        .map(|agent| {
            let marker = if agent.id == app.selected_id {
                ">"
            } else {
                " "
            };
            let indentation = "  ".repeat(agent_depth(agent, &app.agents));
            let state = state_label(agent.state);
            let style = if agent.id == app.selected_id {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!("{marker} {indentation}{}", agent.name), style),
                Span::styled(format!(" [{state}]"), Style::default().fg(Color::DarkGray)),
            ]))
        })
        .collect();
    app.sync_agent_list_selection();
    let agents = List::new(agent_items).block(
        Block::default()
            .title("Agents · Tab / ↑↓")
            .borders(Borders::ALL),
    );
    frame.render_stateful_widget(agents, body[0], &mut app.agent_list_state);

    let detail_regions = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3)])
        .split(body[1]);
    let transcript_title = app
        .snapshot
        .as_ref()
        .map(|snapshot| {
            format!(
                "Transcript · {} [{}] · pending mail {}",
                snapshot.agent.name,
                state_label(snapshot.agent.state),
                snapshot.mailbox.len()
            )
        })
        .unwrap_or_else(|| "Transcript".to_owned());
    let lines = transcript_lines(app.snapshot.as_ref());
    let transcript = Paragraph::new(lines)
        .block(
            Block::default()
                .title(transcript_title)
                .borders(Borders::ALL),
        )
        .wrap(Wrap { trim: false });
    app.transcript_max_scroll = transcript_max_scroll(
        app.snapshot.as_ref(),
        detail_regions[0].width,
        detail_regions[0].height,
    );
    if app.transcript_follow {
        app.transcript_scroll = app.transcript_max_scroll;
    } else {
        app.transcript_scroll = app.transcript_scroll.min(app.transcript_max_scroll);
    }
    frame.render_widget(
        transcript.scroll((app.transcript_scroll, 0)),
        detail_regions[0],
    );

    let input_block = Block::default()
        .title("Input · Enter sends, Backspace edits")
        .borders(Borders::ALL);
    let input_inner = input_block.inner(regions[1]);
    let visible_input = visible_input_suffix(&app.input, input_inner.width as usize);
    let visible_width = Span::raw(visible_input).width();
    frame.render_widget(Paragraph::new(visible_input).block(input_block), regions[1]);
    if !input_inner.is_empty() {
        let cursor_x = input_inner
            .x
            .saturating_add(visible_width.min(input_inner.width.saturating_sub(1) as usize) as u16);
        frame.set_cursor_position((cursor_x, input_inner.y));
    }

    let target_short = short_id(&app.selected_id);
    let root_short = short_id(&app.root_id);
    let status_style = if app.status_error {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Gray)
    };
    let status = Paragraph::new(Line::from(vec![
        Span::styled(
            format!("root {root_short} · viewing {target_short} · "),
            Style::default().fg(Color::Cyan),
        ),
        Span::styled(app.status.as_str(), status_style),
    ]));
    frame.render_widget(status, regions[2]);
}

fn visible_input_suffix(input: &str, max_width: usize) -> &str {
    let mut start = input.len();
    for (candidate_start, _) in input.char_indices().rev() {
        if Span::raw(&input[candidate_start..]).width() > max_width {
            break;
        }
        start = candidate_start;
    }
    &input[start..]
}

fn transcript_max_scroll(snapshot: Option<&Snapshot>, area_width: u16, area_height: u16) -> u16 {
    let content_width = area_width.saturating_sub(2) as usize;
    if content_width == 0 {
        return 0;
    }
    let total_lines: usize = transcript_lines(snapshot)
        .iter()
        .map(|line| wrapped_line_count(line, content_width as u16))
        .sum();
    total_lines
        .saturating_sub(area_height.saturating_sub(2) as usize)
        .min(u16::MAX as usize) as u16
}

fn wrapped_line_count(line: &Line<'_>, max_width: u16) -> usize {
    if max_width == 0 {
        return 0;
    }
    let graphemes: Vec<(bool, usize)> = line
        .styled_graphemes(Style::default())
        .map(|grapheme| {
            (
                grapheme.is_whitespace(),
                Span::raw(grapheme.symbol)
                    .width()
                    .min(usize::from(u16::MAX)),
            )
        })
        .collect();
    if graphemes.is_empty() {
        return 1;
    }

    let max_width = usize::from(max_width);
    let mut rows = 1;
    let mut row_width = 0;
    let mut index = 0;
    while index < graphemes.len() {
        if graphemes[index].0 {
            let width = graphemes[index].1;
            if row_width + width > max_width {
                rows += 1;
                row_width = 0;
            }
            row_width += width;
            index += 1;
            continue;
        }

        let start = index;
        let mut word_width = 0;
        while index < graphemes.len() && !graphemes[index].0 {
            word_width += graphemes[index].1;
            index += 1;
        }
        if row_width > 0 && row_width + word_width > max_width {
            rows += 1;
            row_width = 0;
        }
        for (_, width) in &graphemes[start..index] {
            if *width > max_width {
                continue;
            }
            if row_width + width > max_width {
                rows += 1;
                row_width = 0;
            }
            row_width += width;
        }
    }
    rows
}

fn transcript_lines(snapshot: Option<&Snapshot>) -> Vec<Line<'static>> {
    let Some(snapshot) = snapshot else {
        return vec![Line::from("Loading transcript…")];
    };
    let mut lines = Vec::new();
    if snapshot.messages.is_empty() {
        lines.push(Line::from("No transcript messages yet."));
    }
    for message in &snapshot.messages {
        lines.push(Line::from(Span::styled(
            format!("{}  ", message.role),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )));
        lines.extend(
            message
                .content
                .lines()
                .map(|line| Line::from(line.to_owned())),
        );
        if message.content.is_empty() {
            lines.push(Line::from(""));
        }
    }
    if !snapshot.mailbox.is_empty() {
        lines.push(Line::from(Span::styled(
            "Pending mailbox",
            Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        )));
        for mail in &snapshot.mailbox {
            lines.push(Line::from(format!("#{} {}", mail.id, mail.content)));
        }
    }
    lines
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn state_label(state: AgentState) -> &'static str {
    match state {
        AgentState::Idle => "idle",
        AgentState::Ready => "ready",
        AgentState::Running => "running",
        AgentState::WaitingInput => "waiting_input",
        AgentState::WaitingChild => "waiting_child",
        AgentState::WaitingApproval => "waiting_approval",
        AgentState::Cancelled => "cancelled",
        AgentState::NeedsAttention => "needs_attention",
    }
}

struct TerminalSession {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
    _restore: TerminalRestore,
}

struct TerminalRestore;

impl TerminalSession {
    fn enter() -> Result<Self> {
        enable_raw_mode().context("enabling raw terminal mode")?;
        // Construct before the first fallible terminal operation so even partial
        // alternate-screen setup is restored by Drop.
        let restore = TerminalRestore;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, crossterm::cursor::Hide)
            .context("entering alternate screen")?;
        let terminal =
            Terminal::new(CrosstermBackend::new(stdout)).context("creating terminal backend")?;
        Ok(Self {
            terminal,
            _restore: restore,
        })
    }
}

impl Drop for TerminalRestore {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, crossterm::cursor::Show, LeaveAlternateScreen);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        App, InputAction, MAX_INPUT_BYTES, combine_frontend_and_shutdown, find_or_create_root,
        parse_command, render, submit_input,
    };
    use anyhow::anyhow;
    use demi_core::{
        Agent, AgentState, Command, EffectClass, InvocationIntent, Message, Snapshot, Store,
    };
    use ratatui::{
        Terminal,
        backend::{Backend, TestBackend},
    };

    fn agent(id: &str, parent_id: Option<&str>, root_id: &str, name: &str) -> Agent {
        Agent {
            id: id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
            root_id: root_id.to_owned(),
            name: name.to_owned(),
            state: AgentState::WaitingInput,
            generation: 1,
        }
    }

    fn render_to_string(
        app: &mut App,
        width: u16,
        height: u16,
    ) -> (String, ratatui::layout::Position) {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, app)).unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        let cursor = terminal.backend_mut().get_cursor_position().unwrap();
        (rendered, cursor)
    }

    #[test]
    fn parses_commands_and_reports_single_slash_for_no_argument_errors() {
        assert_eq!(
            parse_command("ask: 🌱 please help").unwrap(),
            InputAction::Send("ask: 🌱 please help".to_owned())
        );
        assert_eq!(
            parse_command("/spawn worker Explain this carefully").unwrap(),
            InputAction::Spawn {
                name: "worker".to_owned(),
                prompt: "Explain this carefully".to_owned(),
            }
        );
        assert_eq!(
            parse_command("/steer keep the Unicode text 🐚").unwrap(),
            InputAction::Steer("keep the Unicode text 🐚".to_owned())
        );
        assert_eq!(parse_command("/retry").unwrap(), InputAction::Retry);
        assert_eq!(
            parse_command("/cancel extra").unwrap_err(),
            "/cancel takes no arguments."
        );
        assert!(parse_command("/spawn worker").is_err());
        assert_eq!(
            parse_command("/code implement this").unwrap(),
            InputAction::Code {
                text: "implement this".into(),
                fanout: 0
            }
        );
        assert_eq!(
            parse_command("/fanout 3 implement this").unwrap(),
            InputAction::Code {
                text: "implement this".into(),
                fanout: 3
            }
        );
        assert!(parse_command("/fanout 9 implement this").is_err());
        assert!(parse_command("/fanout 0 implement this").is_err());
        assert!(parse_command("/unknown").is_err());
    }

    #[test]
    fn narrow_render_shows_the_tail_of_long_unicode_input_and_cursor() {
        let root = agent("root-id", None, "root-id", "Demi");
        let mut app = App::new(root.id.clone());
        app.agents.push(root.clone());
        app.snapshot = Some(Snapshot {
            agent: root,
            messages: vec![],
            mailbox: vec![],
        });
        app.input = format!("hidden-start {} 日本語 🐙", "long input ".repeat(8));

        let (rendered, cursor) = render_to_string(&mut app, 24, 9);
        assert!(
            rendered.replace(' ', "").contains("日本語🐙"),
            "{rendered:?}"
        );
        assert!(!rendered.contains("hidden-start"), "{rendered:?}");
        assert!(cursor.x < 24 && cursor.y < 9, "{cursor:?}");
        assert_eq!(cursor.x, 22, "cursor should follow the visible input tail");
        assert_eq!(cursor.y, 6, "cursor should be in the input row");
    }

    #[test]
    fn selected_agent_is_scrolled_into_view_with_many_children() {
        let root = agent("root-id", None, "root-id", "Demi");
        let mut app = App::new(root.id.clone());
        app.agents.push(root);
        for index in 0..14 {
            app.agents.push(agent(
                &format!("child-{index:02}"),
                Some("root-id"),
                "root-id",
                &format!("child-{index:02}"),
            ));
        }
        app.selected_id = "child-13".to_owned();
        app.snapshot = Some(Snapshot {
            agent: app.agents.last().unwrap().clone(),
            messages: vec![],
            mailbox: vec![],
        });

        let (rendered, _) = render_to_string(&mut app, 60, 11);
        assert!(app.agent_list_state.offset() > 0);
        assert_eq!(app.agent_list_state.selected(), Some(14));
        assert!(rendered.contains("child-13"), "{rendered:?}");
    }

    #[test]
    fn transcript_follows_newest_reply_and_page_down_resumes_at_bottom() {
        let root = agent("root-id", None, "root-id", "Demi");
        let messages = (0..12)
            .map(|index| Message {
                id: index + 1,
                agent_id: root.id.clone(),
                role: "user".to_owned(),
                content: format!("older message {index:02}"),
            })
            .chain(std::iter::once(Message {
                id: 13,
                agent_id: root.id.clone(),
                role: "assistant".to_owned(),
                content: "unique newest reply".to_owned(),
            }))
            .collect();
        let mut app = App::new(root.id.clone());
        app.agents.push(root.clone());
        app.snapshot = Some(Snapshot {
            agent: root,
            messages,
            mailbox: vec![],
        });

        let (rendered, _) = render_to_string(&mut app, 60, 11);
        assert!(app.transcript_max_scroll > 0);
        assert_eq!(app.transcript_scroll, app.transcript_max_scroll);
        assert!(rendered.contains("unique newest reply"), "{rendered:?}");

        app.scroll_transcript_up();
        assert!(!app.transcript_follow);
        let (older_view, _) = render_to_string(&mut app, 60, 11);
        assert!(!older_view.contains("unique newest reply"));
        app.scroll_transcript_down();
        assert!(app.transcript_follow);
        let (resumed_view, _) = render_to_string(&mut app, 60, 11);
        assert!(resumed_view.contains("unique newest reply"));
    }

    #[test]
    fn transcript_tail_accounts_for_wrapping_at_narrow_widths() {
        let root = agent("root-id", None, "root-id", "Demi");
        let mut app = App::new(root.id.clone());
        app.agents.push(root.clone());
        app.snapshot = Some(Snapshot {
            agent: root.clone(),
            messages: vec![Message {
                id: 1,
                agent_id: root.id.clone(),
                role: "assistant".to_owned(),
                content: format!("{}UNIQUE_TAIL", "abcdefgh ".repeat(20)),
            }],
            mailbox: vec![],
        });

        let (rendered, _) = render_to_string(&mut app, 20, 9);
        assert!(rendered.contains("UNIQUE_TAIL"), "{rendered:?}");
        assert_eq!(app.transcript_scroll, app.transcript_max_scroll);
    }

    #[test]
    fn input_limit_is_byte_bounded_without_splitting_unicode() {
        let mut app = App::new("root-id".to_owned());
        app.input = "a".repeat(MAX_INPUT_BYTES - 1);
        app.push_input('x');
        assert_eq!(app.input.len(), MAX_INPUT_BYTES);
        app.push_input('界');
        assert_eq!(app.input.len(), MAX_INPUT_BYTES);
        assert!(app.status_error);
        assert!(app.status.contains("65536 bytes"));
    }

    #[tokio::test]
    async fn submit_errors_preserve_the_input_for_correction() {
        let store = Store::memory().await.unwrap();
        let store = store.local_client();
        let mut app = App::new("missing-root".to_owned());
        app.selected_id = "missing-agent".to_owned();
        app.input = "please keep this prompt".to_owned();
        assert!(!submit_input(&mut app, &store).await.unwrap());
        assert_eq!(app.input, "please keep this prompt");
        assert!(app.status_error);

        app.input = "/cancel extra".to_owned();
        assert!(!submit_input(&mut app, &store).await.unwrap());
        assert_eq!(app.input, "/cancel extra");
        assert_eq!(app.status, "/cancel takes no arguments.");
    }

    #[tokio::test]
    async fn blocked_unknown_effect_retry_keeps_input_and_warns_about_cost_in_help() {
        let store = Store::memory().await.unwrap();
        let root = store
            .execute(
                "root",
                Command::CreateRoot {
                    name: "root".to_owned(),
                },
            )
            .await
            .unwrap();
        let child = store
            .execute(
                "child",
                Command::Spawn {
                    parent_id: root.agent_id,
                    name: "worker".to_owned(),
                    prompt: "seed".to_owned(),
                },
            )
            .await
            .unwrap();
        let work = store.claim(&child.agent_id).await.unwrap().unwrap();
        store
            .prepare_invocation(InvocationIntent {
                id: "unknown-write".to_owned(),
                run_id: work.run_id,
                agent_id: child.agent_id.clone(),
                generation: work.generation,
                class: EffectClass::Unsafe,
                version: "v1".to_owned(),
                target: "workspace".to_owned(),
                scope: "repo".to_owned(),
                policy: "operator-reconcile".to_owned(),
                operation_fingerprint: "test-operation".to_owned(),
                recipient_key: None,
                retry_of: None,
            })
            .await
            .unwrap();
        assert!(store.start_invocation("unknown-write").await.unwrap());
        assert_eq!(store.recover().await.unwrap(), 1);

        let store = store.local_client();
        let mut app = App::new(child.agent_id.clone());
        app.selected_id = child.agent_id;
        app.input = "/retry".to_owned();
        assert!(!submit_input(&mut app, &store).await.unwrap());
        assert_eq!(app.input, "/retry");
        assert!(app.status_error);
        assert!(
            app.status
                .contains("resolve unknown unsafe/reconcilable effects")
        );

        app.input = "/help".to_owned();
        assert!(!submit_input(&mut app, &store).await.unwrap());
        assert!(app.status.contains("/retry (may duplicate provider cost)"));
    }

    #[tokio::test]
    async fn frontend_adapter_uses_scoped_atomic_snapshots_and_durable_replay() {
        let store = Store::memory().await.unwrap();
        let owner = store.local_client();
        let root = find_or_create_root(&owner).await.unwrap();
        owner
            .submit(
                "hidden-root",
                demi_core::client::ClientCommand::CreateRoot {
                    name: "other root".into(),
                },
            )
            .await
            .unwrap();
        let client = owner.for_root(&root).await.unwrap();
        let mut app = App::new(root.clone());
        app.refresh(&client).await.unwrap();
        assert_eq!(app.agents.len(), 1);
        let initial = app.cursor;
        app.input = "/spawn worker durable prompt".into();
        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert_eq!(app.agents.len(), 2);
        assert_ne!(app.selected_id, root);
        assert!(app.cursor > initial);
        let work = store.claim(&app.selected_id).await.unwrap().unwrap();
        store
            .finish(&work, "final after missed progress", false)
            .await
            .unwrap();
        app.refresh_events(&client).await.unwrap();
        assert!(
            app.snapshot
                .as_ref()
                .unwrap()
                .messages
                .iter()
                .any(|message| message.content == "final after missed progress")
        );
        let cursor = app.cursor;
        app.refresh_events(&client).await.unwrap();
        assert_eq!(app.cursor, cursor);
        assert_eq!(
            app.snapshot
                .as_ref()
                .unwrap()
                .messages
                .iter()
                .filter(|message| message.role == "assistant")
                .count(),
            1
        );
    }

    #[test]
    fn shutdown_failure_is_not_hidden_by_a_frontend_error() {
        let error = combine_frontend_and_shutdown(
            Err(anyhow!("frontend failed")),
            Err(anyhow!("database cleanup failed")),
        )
        .unwrap_err();
        let report = format!("{error:#}");
        assert!(report.contains("frontend failed"));
        assert!(report.contains("database cleanup failed"));
    }
}
