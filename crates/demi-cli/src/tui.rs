use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    io,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::resource_runtime::{
    ResourceAwareNativeHost, ResourceSession, editor_provenance, prompt_editor_text,
    skill_editor_text,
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
    conversation::{ActivationMode, BranchInput, ConversationView},
    native_policy::NativePolicy,
};
use futures_util::StreamExt;
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap},
};
use tokio::time::interval;
use uuid::Uuid;

#[cfg(test)]
#[path = "tui_compaction_tests.rs"]
mod compaction_tests;
#[cfg(test)]
#[path = "tui_login_tests.rs"]
mod login_tests;
#[path = "tui_login.rs"]
mod login_ui;
#[cfg(test)]
#[path = "tui_recovery_tests.rs"]
mod recovery_tests;
#[path = "tui_recovery.rs"]
mod recovery_ui;
use recovery_ui::{handle_recovery_key, render_recovery};

const ROOT_NAME: &str = "Demi";
const MAX_INPUT_BYTES: usize = 64 * 1024;
const TRANSCRIPT_PAGE_SIZE: u16 = 8;
const STARTUP_STATUS: &str =
    "Paused: send input or /resume to continue this conversation · /direct toggles role · /help";
const DOUBLE_ESCAPE_WINDOW: Duration = Duration::from_millis(500);

pub async fn run(
    store: Store,
    provider: Arc<dyn Provider>,
    routed: Option<Arc<demi_provider::routing::RoutedProvider>>,
    codex_auth: Option<Arc<demi_provider::codex::auth::CodexAuth>>,
    limits: demi_core::tasks::WorkerLimits,
) -> Result<()> {
    // Resolve this TUI conversation before creating the Store-bound native policy.
    // Policy/runtime startup is paused, so opening cannot schedule Ready work.
    let owner = store.local_client();
    let root_id = find_or_create_root(&owner)
        .await
        .context("selecting the TUI conversation")?;
    let cwd = std::env::current_dir().context("reading the assigned working directory")?;
    let resources = Arc::new(
        ResourceSession::discover_for_tui(&cwd)
            .context("discovering conventional text resources")?,
    );
    let execution = demi_workspace::native_tools::OrdinaryNativeHost::execution(cwd).await?;
    let host = Arc::new(ResourceAwareNativeHost::new(Arc::clone(&resources)));
    let policy = store
        .native_policy(&root_id, host.tools(), execution)
        .await
        .context("binding native task policy")?;
    store.configure_worker_limits(&policy, limits).await?;
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider,
        RuntimeConfig::default(),
        policy.clone(),
        host,
    )
    .await
    .context("starting paused native task runtime")?;

    let frontend = run_frontend(store, root_id, policy, routed, resources, codex_auth).await;
    let shutdown = runtime
        .shutdown()
        .await
        .context("shutting down TUI runtime");
    combine_frontend_and_shutdown(frontend, shutdown)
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

async fn run_frontend(
    store: Store,
    root_id: AgentId,
    policy: NativePolicy,
    routed: Option<Arc<demi_provider::routing::RoutedProvider>>,
    resources: Arc<ResourceSession>,
    codex_auth: Option<Arc<demi_provider::codex::auth::CodexAuth>>,
) -> Result<()> {
    let owner = store.local_client();
    let client = owner.for_root(&root_id).await?;
    let mut app = App::with_native_policy(root_id.clone(), policy);
    app.attach_session(store.clone(), routed);
    app.login.auth = codex_auth;
    if app.login.auth.is_some() {
        app.set_status(
            "Codex subscription selected · /login signs in without resuming work.".into(),
        );
    }
    app.attach_resources(resources);
    app.restore_input_target().await?;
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

    let result = async {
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
    .await;
    // Directory workers are inert but can own joined OS calls. Dismiss/quit must
    // never drop their futures on the foreground or process a late acceptance.
    app.login.shutdown().await;
    app.recovery_directory = None;
    while app.recovery_workers.join_next().await.is_some() {}
    result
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
    if let Some(root) = store
        .agents()
        .await?
        .into_iter()
        .find(|agent| agent.id == agent.root_id && agent.name == ROOT_NAME)
    {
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
    if app.login.open {
        return Ok(login_ui::handle_login_key(key, app));
    }
    if app.recovery.is_some() {
        if key.code == KeyCode::Esc {
            app.recovery = None;
            app.recovery_directory = None;
            app.escape_tracker.reset();
            return Ok(false);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(true);
        }
        handle_recovery_key(key, app, store).await?;
        return Ok(false);
    }
    if key.code == KeyCode::Esc {
        let tree_was_open = app.tree_open;
        match app.handle_escape(Instant::now()) {
            EscapeDisposition::ReservedTreeGesture => app.open_tree(store).await?,
            EscapeDisposition::Single if app.input_preview_open => {
                app.close_input_preview(false);
            }
            EscapeDisposition::Single => {}
        }
        if tree_was_open && !app.tree_open {
            app.refresh(store).await?;
        }
        return Ok(false);
    }
    app.escape_tracker.reset();

    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Ok(true);
    }

    if app.tree_open {
        handle_tree_key(key, app, store).await?;
        return Ok(false);
    }

    if app.input_preview_open {
        match key.code {
            KeyCode::Enter => app.close_input_preview(true),
            KeyCode::Up => app.input_preview_scroll = app.input_preview_scroll.saturating_sub(1),
            KeyCode::Down => app.input_preview_scroll = app.input_preview_scroll.saturating_add(1),
            KeyCode::PageUp => {
                app.input_preview_scroll = app
                    .input_preview_scroll
                    .saturating_sub(TRANSCRIPT_PAGE_SIZE)
            }
            KeyCode::PageDown => {
                app.input_preview_scroll = app
                    .input_preview_scroll
                    .saturating_add(TRANSCRIPT_PAGE_SIZE)
            }
            KeyCode::Home => app.input_preview_scroll = 0,
            KeyCode::End => app.input_preview_scroll = u16::MAX,
            _ => {}
        }
        return Ok(false);
    }

    match key.code {
        KeyCode::Tab => {
            if app.completion_open() {
                app.insert_selected_completion();
            } else {
                app.cycle_selection(false);
                refresh_after_navigation(app, store).await;
            }
        }
        KeyCode::BackTab => {
            if app.completion_open() {
                app.move_completion_selection(true);
            } else {
                app.cycle_selection(true);
                refresh_after_navigation(app, store).await;
            }
        }
        KeyCode::Down => {
            if app.completion_open() {
                app.move_completion_selection(false);
            } else {
                app.cycle_selection(false);
                refresh_after_navigation(app, store).await;
            }
        }
        KeyCode::Up => {
            if app.completion_open() {
                app.move_completion_selection(true);
            } else {
                app.cycle_selection(true);
                refresh_after_navigation(app, store).await;
            }
        }
        KeyCode::PageDown => app.scroll_transcript_down(),
        KeyCode::PageUp => app.scroll_transcript_up(),
        KeyCode::Home if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.transcript_follow = false;
            app.transcript_scroll = 0;
        }
        KeyCode::End => app.transcript_follow = true,
        KeyCode::Enter => {
            if app.completion_open() && app.insert_selected_completion() {
                return Ok(false);
            }
            return submit_input(app, store).await;
        }
        KeyCode::Backspace => {
            // String::pop removes one Unicode scalar value, never half a UTF-8 sequence.
            app.input.pop();
            app.input_edited();
        }
        KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.open_input_preview();
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.clear_input();
        }
        KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.push_input(character);
        }
        _ => {}
    }
    Ok(false)
}

async fn browse_tree_branch(app: &mut App, client: &Client) -> Result<()> {
    let Some(branch) = app
        .conversation
        .as_ref()
        .and_then(|v| v.branches.get(app.tree_selection))
        .cloned()
    else {
        return Ok(());
    };
    let branch_id = branch.id.clone();
    app.drafts
        .insert(app.selected_id.clone(), app.input.clone());
    app.selected_id = branch.foreground_id.clone();
    app.input = app
        .drafts
        .get(&app.selected_id)
        .cloned()
        .unwrap_or_default();
    app.input_edited();
    app.transcript_follow = true;
    app.tree_message = 0;
    app.refresh(client).await?;

    let Some(view) = &app.conversation else {
        app.set_error("Conversation tree changed while browsing; reopen /tree.".into());
        return Ok(());
    };
    let Some(index) = view.branches.iter().position(|b| b.id == branch_id) else {
        app.set_error("Selected branch disappeared while browsing; reopen /tree.".into());
        return Ok(());
    };
    app.tree_selection = index;
    let snapshot_matches = app.visible_branch.as_deref() == Some(branch_id.as_str())
        && app
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.agent.id == branch.foreground_id);
    if !snapshot_matches {
        app.set_error("Selected branch transcript changed; refresh /tree before forking.".into());
    }
    Ok(())
}

async fn handle_tree_key(key: KeyEvent, app: &mut App, client: &Client) -> Result<()> {
    if app.activation_dialog {
        let mode = match key.code {
            KeyCode::Char('w') => Some(ActivationMode::Wait),
            KeyCode::Char('s') => Some(ActivationMode::Stop),
            KeyCode::Char('c') => {
                app.activation_dialog = false;
                None
            }
            _ => None,
        };
        if let Some(mode) = mode {
            if let Some(view) = &app.conversation {
                let target = view.branches.get(app.tree_selection).map(|b| b.id.clone());
                if let Some(target) = target {
                    match client
                        .activate_conversation(
                            &Uuid::new_v4().to_string(),
                            view.token.clone(),
                            &target,
                            mode,
                        )
                        .await
                    {
                        Ok(_) => {
                            app.activation_dialog = false;
                            app.tree_open = false;
                            app.set_status("Activation intent saved. Waiting for affected attempts and retained hosts to JOIN. Conversation only; workspace unchanged. Uncertain effects/old processes may remain. No automatic resume.".into());
                        }
                        Err(e) => app.set_error(e.to_string()),
                    }
                }
            }
            app.refresh(client).await?;
        }
        return Ok(());
    }
    match key.code {
        KeyCode::Up | KeyCode::Down => {
            let len = app.conversation.as_ref().map_or(0, |v| v.branches.len());
            if len > 0 {
                app.tree_selection = if key.code == KeyCode::Up {
                    (app.tree_selection + len - 1) % len
                } else {
                    (app.tree_selection + 1) % len
                };
                app.tree_message = 0;
                browse_tree_branch(app, client).await?;
            }
        }
        KeyCode::PageUp => app.tree_message = app.tree_message.saturating_sub(1),
        KeyCode::PageDown => {
            let count = app.snapshot.as_ref().map_or(0, |s| {
                s.messages.iter().filter(|m| m.role == "user").count()
            });
            app.tree_message = (app.tree_message + 1).min(count.saturating_sub(1));
        }
        KeyCode::Enter => {
            app.tree_open = false;
            app.set_status("Browsing history. Input is read-only unless this is the active branch. Conversation only; workspace unchanged.".into());
            app.refresh(client).await?;
        }
        KeyCode::Char('a') => app.activation_dialog = true,
        KeyCode::Char('c') => {
            if let Some(view) = &app.conversation
                && view.pending.is_some()
            {
                match client
                    .activate_conversation(
                        &Uuid::new_v4().to_string(),
                        view.token.clone(),
                        &view.token.branch_id,
                        ActivationMode::Cancel,
                    )
                    .await
                {
                    Ok(_) => app
                        .set_status("Pending activation cancelled; unsent input preserved.".into()),
                    Err(e) => app.set_error(e.to_string()),
                }
                app.refresh(client).await?;
            }
        }
        KeyCode::Char('f') => {
            let branch = app
                .conversation
                .as_ref()
                .and_then(|view| view.branches.get(app.tree_selection))
                .cloned();
            let Some(branch) = branch else {
                return Ok(());
            };
            let snapshot_matches = app.visible_branch.as_deref() == Some(branch.id.as_str())
                && app
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.agent.id == branch.foreground_id);
            if !snapshot_matches {
                browse_tree_branch(app, client).await?;
                app.set_error("Selected branch transcript refreshed; press f again to fork the current user message.".into());
                return Ok(());
            }
            let message = app
                .snapshot
                .as_ref()
                .and_then(|snapshot| {
                    snapshot
                        .messages
                        .iter()
                        .filter(|message| message.role == "user")
                        .nth(app.tree_message)
                })
                .cloned();
            if let Some(message) = message {
                match client
                    .fork_conversation(&Uuid::new_v4().to_string(), &branch.id, message.id)
                    .await
                {
                    Ok(receipt) => {
                        app.drafts
                            .insert(app.selected_id.clone(), app.input.clone());
                        app.selected_id = receipt.agent_id;
                        app.input = message.content;
                        app.input_edited();
                        app.tree_open = false;
                        app.refresh(client).await?;
                        app.set_status("Fork created PAUSED. Edit is UNSENT; activate intentionally in /tree before sending. Conversation only; workspace unchanged.".into());
                    }
                    Err(e) => app.set_error(e.to_string()),
                }
            }
        }
        _ => {}
    }
    Ok(())
}

async fn refresh_after_navigation(app: &mut App, store: &Client) {
    if let Err(error) = app.refresh(store).await {
        app.set_error(format!("refresh failed: {error:#}"));
    }
}

async fn submit_input(app: &mut App, store: &Client) -> Result<bool> {
    if app.input.trim().is_empty() {
        app.clear_input();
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
        InputAction::Login => {
            match app.login.start() {
                Ok(()) => {
                    app.clear_input();
                    app.escape_tracker.reset();
                }
                Err(error) => app.set_error(error.to_string()),
            }
            return Ok(false);
        }
        InputAction::Recovery | InputAction::Retry => {
            app.recovery = Some(store.recovery_view(&app.selected_id).await?);
            app.recovery_selection = 0;
            app.recovery_scroll = 0;
            app.clear_input();
            return Ok(false);
        }
        InputAction::Tree => {
            app.clear_input();
            app.open_tree(store).await?;
            return Ok(false);
        }
        InputAction::Skill(name) => {
            match load_skill_for_editor(app, &name) {
                Ok((text, provenance)) => {
                    app.input = text;
                    app.input_edited();
                    app.open_input_preview();
                    app.set_status(format!(
                        "{provenance}; review the untrusted skill page, then submit explicitly to send."
                    ));
                }
                Err(error) => app.set_error(error),
            }
            return Ok(false);
        }
        InputAction::Prompt(name, arguments) => {
            match render_prompt_for_editor(app, &name, &arguments) {
                Ok((text, provenance)) => {
                    app.input = text;
                    app.input_edited();
                    app.open_input_preview();
                    app.set_status(format!(
                        "{provenance}; untrusted prompt expanded into the editor, review then submit."
                    ));
                }
                Err(error) => app.set_error(error),
            }
            return Ok(false);
        }
        InputAction::Resources => {
            app.clear_input();
            app.set_status(resource_snapshot_status(app));
            return Ok(false);
        }
        InputAction::Help => {
            app.clear_input();
            app.set_status(app.help_text());
        }
        InputAction::Root => {
            app.clear_input();
            app.selected_id = app.active_foreground();
            app.transcript_follow = true;
            app.transcript_scroll = 0;
            app.set_status(
                "Viewing the conversation root; ordinary input targets the selected agent."
                    .to_owned(),
            );
        }
        InputAction::SessionControl(command, args) => {
            match app.session_control(&command, &args).await {
                Ok(status) => {
                    app.clear_input();
                    app.set_status(status);
                }
                Err(error) => {
                    app.set_error(error.to_string());
                    return Ok(false);
                }
            }
        }
        InputAction::Direct => {
            let Some(policy) = app.native_policy.clone() else {
                app.set_error("native task policy is unavailable".to_owned());
                return Ok(false);
            };
            app.direct_work = !app.direct_work;
            policy.set_direct_work(app.direct_work);
            app.clear_input();
            app.set_status(if app.direct_work {
                "Direct work enabled for subsequent foreground turns in this session.".to_owned()
            } else {
                "Emissary mode restored for subsequent foreground turns in this session.".to_owned()
            });
        }
        InputAction::Compact(focus) => {
            if app.history_readonly() {
                app.set_error(
                    "History is read-only; activate the branch before compaction.".into(),
                );
                return Ok(false);
            }
            let Some(view) = &app.conversation else {
                return Ok(false);
            };
            match store
                .compact_conversation(
                    &Uuid::new_v4().to_string(),
                    view.token.clone(),
                    &app.selected_id,
                    &focus,
                )
                .await
            {
                Ok(_) => {
                    app.clear_input();
                    app.set_status("Compaction requested. Source history is unchanged; summarization may use the selected provider. Budget is estimated, not a token/$ guarantee.".into());
                }
                Err(e) => app.set_error(e.to_string()),
            }
        }
        InputAction::Resume => {
            let Some(policy) = app.native_policy.clone() else {
                app.set_error("native task policy is unavailable".to_owned());
                return Ok(false);
            };
            if app.history_readonly() {
                app.set_error("History is read-only. Open /tree and intentionally activate this branch first.".into());
                return Ok(false);
            }
            if let Some(view) = &app.conversation
                && let Err(error) = store
                    .submit_branch_input(
                        &Uuid::new_v4().to_string(),
                        view.token.clone(),
                        BranchInput::Resume,
                    )
                    .await
            {
                app.set_error(error.to_string());
                return Ok(false);
            }
            policy.activate();
            app.conversation_active = true;
            app.clear_input();
            app.set_status("This conversation is resumed; Ready work may run. Uncertain work is not retried automatically.".to_owned());
        }
        action => {
            let target_id = app.selected_id.clone();
            let command = match &action {
                InputAction::Send(text) => Command::Send {
                    target_id: target_id.clone(),
                    text: text.clone(),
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
                InputAction::Recovery
                | InputAction::Compact(_)
                | InputAction::SessionControl(_, _)
                | InputAction::Skill(_)
                | InputAction::Prompt(_, _)
                | InputAction::Resources
                | InputAction::Login
                | InputAction::Direct
                | InputAction::Resume
                | InputAction::Root
                | InputAction::Tree
                | InputAction::Help
                | InputAction::Quit => unreachable!(),
            };
            if app.history_readonly() {
                app.set_error("History is read-only; unsent input preserved. Use /tree then Activate (Wait/Stop). Conversation only; workspace unchanged.".into());
                return Ok(false);
            }
            let accepted = if let Some(view) = &app.conversation {
                match &action {
                    InputAction::Send(text) => store
                        .submit_branch_input(
                            &Uuid::new_v4().to_string(),
                            view.token.clone(),
                            BranchInput::Send {
                                target_id: target_id.clone(),
                                text: text.clone(),
                            },
                        )
                        .await
                        .map(|_| ()),
                    InputAction::Steer(text) => store
                        .submit_branch_input(
                            &Uuid::new_v4().to_string(),
                            view.token.clone(),
                            BranchInput::Steer {
                                target_id: target_id.clone(),
                                text: text.clone(),
                            },
                        )
                        .await
                        .map(|_| ()),
                    _ => store
                        .submit(&Uuid::new_v4().to_string(), command)
                        .await
                        .map(|_| ()),
                }
            } else {
                store
                    .submit(&Uuid::new_v4().to_string(), command)
                    .await
                    .map(|_| ())
            };
            match accepted {
                Ok(_) => {
                    app.clear_input();
                    if matches!(
                        &action,
                        InputAction::Send(_) | InputAction::Steer(_) | InputAction::Retry
                    ) && let Some(policy) = &app.native_policy
                    {
                        policy.activate();
                        app.conversation_active = true;
                    }
                    match action {
                        InputAction::Send(_) => app.set_status(format!(
                            "Message sent to {}; this conversation is active.",
                            target_id
                        )),
                        InputAction::Steer(_) => app.set_status(format!(
                            "Steer queued for {}; this conversation is active.",
                            target_id
                        )),
                        InputAction::Cancel => {
                            app.set_status(format!("Cancellation requested for {}.", target_id))
                        }
                        InputAction::Retry => app.set_status(format!(
                            "Retry requested for {}. This may duplicate provider cost.",
                            target_id
                        )),
                        InputAction::Recovery
                        | InputAction::Compact(_)
                        | InputAction::SessionControl(_, _)
                        | InputAction::Skill(_)
                        | InputAction::Prompt(_, _)
                        | InputAction::Resources
                        | InputAction::Login
                        | InputAction::Direct
                        | InputAction::Resume
                        | InputAction::Root
                        | InputAction::Tree
                        | InputAction::Help
                        | InputAction::Quit => unreachable!(),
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

fn load_skill_for_editor(app: &App, name: &str) -> std::result::Result<(String, String), String> {
    let resources = app
        .resource_session
        .as_ref()
        .filter(|resources| resources.backend_available())
        .ok_or_else(|| {
            "text resource discovery is unavailable; no skills were loaded".to_owned()
        })?;
    let skill = resources
        .select_skill(name)
        .map_err(resource_error_message)?;
    let provenance = editor_provenance(skill.instructions().provenance());
    let text = skill_editor_text(&skill);
    if text.len() > demi_core::provider::MAX_ORDINARY_MESSAGE_BYTES {
        return Err(
            "skill page exceeds the editor/message limit; use inspect_skill pages instead"
                .to_owned(),
        );
    }
    Ok((text, provenance))
}

fn render_prompt_for_editor(
    app: &App,
    name: &str,
    raw_arguments: &str,
) -> std::result::Result<(String, String), String> {
    let resources = app
        .resource_session
        .as_ref()
        .filter(|resources| resources.backend_available())
        .ok_or_else(|| {
            "text resource discovery is unavailable; no prompts were loaded".to_owned()
        })?;
    let prompt = resources
        .select_prompt(name)
        .map_err(resource_error_message)?;
    let variables = parse_template_arguments(raw_arguments)?;
    let rendered = prompt.render(&variables).map_err(|error| match error {
        demi_resources::TemplateError::MissingVariable(name) => format!(
            "Missing template value `{name}`; add it as KEY=VALUE (quote values containing spaces)."
        ),
        other => other.to_string(),
    })?;
    let provenance = editor_provenance(prompt.template().provenance());
    let text = prompt_editor_text(&prompt, rendered.text());
    if text.len() > demi_core::provider::MAX_ORDINARY_MESSAGE_BYTES {
        return Err(
            "rendered prompt exceeds the editor/message limit; it was not inserted".to_owned(),
        );
    }
    Ok((text, provenance))
}

fn resource_snapshot_status(app: &App) -> String {
    let Some(resources) = &app.resource_session else {
        return "Text resource discovery is unavailable; no skills or prompts were loaded."
            .to_owned();
    };
    if !resources.backend_available() {
        return "Text resource discovery is unavailable; the confined resource filesystem backend failed closed, so no skills or prompts were loaded. Ordinary native file tools are independent.".to_owned();
    }
    let skills = resources
        .catalog()
        .resources()
        .iter()
        .filter(|resource| resource.kind() == demi_resources::ResourceKind::Skill)
        .count();
    let prompts = resources
        .catalog()
        .resources()
        .iter()
        .filter(|resource| resource.kind() == demi_resources::ResourceKind::PromptTemplate)
        .count();
    format!(
        "Resource snapshot {}: {skills} skill(s), {prompts} prompt template(s), {} safe diagnostic(s). Use /skill NAME or /prompt NAME; restart TUI to rediscover.",
        resources.catalog().generation(),
        resources.catalog().diagnostics().len()
    )
}

fn resource_error_message(error: demi_resources::ResourceError) -> String {
    match error {
        demi_resources::ResourceError::StaleDiscovery => {
            "resource metadata changed since discovery; restart the TUI to load a new snapshot"
                .to_owned()
        }
        demi_resources::ResourceError::NotFound => {
            "resource is not in this TUI discovery snapshot; check its name or restart to reload"
                .to_owned()
        }
        demi_resources::ResourceError::WrongKind => "resource has the wrong kind".to_owned(),
        demi_resources::ResourceError::Unavailable => {
            "resource source is unavailable or the selected file was removed; restart to reload"
                .to_owned()
        }
        demi_resources::ResourceError::InvalidUtf8 => {
            "resource content is not valid UTF-8".to_owned()
        }
        demi_resources::ResourceError::ContentTooLarge => {
            "resource exceeds its content limit".to_owned()
        }
        demi_resources::ResourceError::MalformedTemplate => {
            "prompt template has malformed interpolation syntax".to_owned()
        }
    }
}

fn parse_template_arguments(input: &str) -> std::result::Result<BTreeMap<String, String>, String> {
    let tokens = lex_template_arguments(input)?;
    let mut variables = BTreeMap::new();
    for token in tokens {
        let Some((name, value)) = token.split_once('=') else {
            return Err(
                "template arguments must use KEY=VALUE; quote values containing spaces".to_owned(),
            );
        };
        if !valid_template_variable(name)
            || variables
                .insert(name.to_owned(), value.to_owned())
                .is_some()
        {
            return Err("template argument name is invalid or duplicated".to_owned());
        }
    }
    Ok(variables)
}

fn lex_template_arguments(input: &str) -> std::result::Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut started = false;
    for character in input.chars() {
        if escaped {
            token.push(character);
            escaped = false;
            started = true;
        } else if character == '\\' {
            escaped = true;
            started = true;
        } else if let Some(active_quote) = quote {
            if character == active_quote {
                quote = None;
            } else {
                token.push(character);
            }
            started = true;
        } else if matches!(character, '\'' | '"') {
            quote = Some(character);
            started = true;
        } else if character.is_whitespace() {
            if started {
                tokens.push(std::mem::take(&mut token));
                started = false;
            }
        } else {
            token.push(character);
            started = true;
        }
    }
    if escaped || quote.is_some() {
        return Err("template argument quoting is incomplete".to_owned());
    }
    if started {
        tokens.push(token);
    }
    Ok(tokens)
}

fn valid_template_variable(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && name.len() <= 64
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InputAction {
    Login,
    Recovery,
    Compact(String),
    SessionControl(String, String),
    Skill(String),
    Prompt(String, String),
    Resources,
    Send(String),
    Steer(String),
    Cancel,
    Retry,
    Root,
    Tree,
    Resume,
    Direct,
    Quit,
    Help,
}

fn parse_command(input: &str) -> std::result::Result<InputAction, String> {
    // A doubled leading slash escapes command parsing and sends one literal slash.
    if let Some(literal) = input.strip_prefix("//") {
        return Ok(InputAction::Send(format!("/{literal}")));
    }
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
        "/skill" if !rest.is_empty() && !rest.chars().any(char::is_whitespace) => {
            Ok(InputAction::Skill(rest.to_owned()))
        }
        "/skill" => Err("Usage: /skill NAME".to_owned()),
        "/prompt" if !rest.is_empty() => {
            let mut pieces = rest.splitn(2, char::is_whitespace);
            let name = pieces.next().unwrap_or_default();
            let arguments = pieces.next().unwrap_or_default().trim();
            if name.is_empty() {
                Err("Usage: /prompt NAME [KEY=VALUE ...]".to_owned())
            } else {
                Ok(InputAction::Prompt(name.to_owned(), arguments.to_owned()))
            }
        }
        "/prompt" => Err("Usage: /prompt NAME [KEY=VALUE ...]".to_owned()),
        "/resources" if rest.is_empty() => Ok(InputAction::Resources),
        "/resources" => Err("/resources takes no arguments.".to_owned()),
        "/models" | "/limits" if rest.is_empty() => Ok(InputAction::SessionControl(
            command[1..].into(),
            String::new(),
        )),
        "/default-model" | "/cheap-model" | "/worker-model" | "/permit" | "/deny" | "/import"
            if !rest.is_empty() =>
        {
            Ok(InputAction::SessionControl(
                command[1..].into(),
                rest.into(),
            ))
        }
        "/models" | "/limits" | "/default-model" | "/cheap-model" | "/worker-model" | "/permit"
        | "/deny" => Err(format!(
            "Usage: {command} {}",
            if matches!(command, "/models" | "/limits") {
                "(no arguments)"
            } else if matches!(command, "/permit" | "/deny") {
                "REQUEST_ID"
            } else {
                "ELIGIBLE_MODEL"
            }
        )),
        "/compact" => Ok(InputAction::Compact(if rest.is_empty() {
            "Preserve goals, evidence, uncertainty, and pending work".into()
        } else {
            rest.into()
        })),
        "/steer" if !rest.is_empty() => Ok(InputAction::Steer(rest.to_owned())),
        "/steer" => Err("Usage: /steer TEXT".to_owned()),
        "/cancel" if rest.is_empty() => Ok(InputAction::Cancel),
        "/retry" if rest.is_empty() => Ok(InputAction::Retry),
        "/recover" if rest.is_empty() => Ok(InputAction::Recovery),
        "/recover" => Err("/recover takes no arguments.".into()),
        "/root" if rest.is_empty() => Ok(InputAction::Root),
        "/tree" if rest.is_empty() => Ok(InputAction::Tree),
        "/resume" if rest.is_empty() => Ok(InputAction::Resume),
        "/direct" if rest.is_empty() => Ok(InputAction::Direct),
        "/quit" if rest.is_empty() => Ok(InputAction::Quit),
        "/help" if rest.is_empty() => Ok(InputAction::Help),
        "/login" if rest.is_empty() => Ok(InputAction::Login),
        "/login" => Err("/login takes no arguments.".into()),
        "/cancel" | "/retry" | "/root" | "/tree" | "/resume" | "/direct" | "/quit" | "/help" => {
            Err(format!("{command} takes no arguments."))
        }
        _ => Err(format!("Unknown command: {command}. Type /help for help.")),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SlashCommand {
    name: String,
    description: String,
    argument_hint: Option<String>,
    insert_text: String,
}

impl SlashCommand {
    fn new(name: &str, description: &str, argument_hint: Option<&str>) -> Self {
        let mut insert_text = format!("/{name}");
        if argument_hint.is_some() {
            insert_text.push(' ');
        }
        Self {
            name: name.to_owned(),
            description: description.to_owned(),
            argument_hint: argument_hint.map(str::to_owned),
            insert_text,
        }
    }

    fn with_insert_text(mut self, insert_text: &str) -> Self {
        self.insert_text = insert_text.to_owned();
        self
    }
}

// Content-only runtime catalog: later resources, model controls, direct mode, and
// compaction can register entries without coupling the picker to their handlers.
#[derive(Default)]
struct SlashCommandCatalog {
    commands: BTreeMap<String, SlashCommand>,
}

impl SlashCommandCatalog {
    fn with_builtins() -> Self {
        let mut catalog = Self::default();
        for command in [
            SlashCommand::new("cancel", "Request cancellation of the viewed agent", None),
            SlashCommand::new(
                "compact",
                "Compact context using selected provider; originals retained",
                Some("[FOCUSED INSTRUCTIONS]"),
            ),
            SlashCommand::new(
                "direct",
                "Toggle direct work for subsequent turns in this session",
                None,
            ),
            SlashCommand::new("help", "Show available commands", None),
            SlashCommand::new(
                "prompt",
                "Expand an untrusted prompt template into the editor",
                Some("NAME [KEY=VALUE ...]"),
            )
            .with_insert_text("/prompt "),
            SlashCommand::new("quit", "Exit Demi", None),
            SlashCommand::new(
                "resources",
                "Show the current discovered resource snapshot",
                None,
            ),
            SlashCommand::new("resume", "Resume Ready work in this conversation", None),
            SlashCommand::new(
                "recover",
                "Inspect known/unknown operations; choose linked Retry, Stop or investigation",
                None,
            ),
            SlashCommand::new(
                "retry",
                "Retry the viewed agent (may duplicate provider cost)",
                None,
            ),
            SlashCommand::new("root", "Return to the active branch emissary", None),
            SlashCommand::new(
                "tree",
                "Browse conversation branches (also double Escape); workspace unchanged",
                None,
            ),
            SlashCommand::new(
                "skill",
                "Load an untrusted skill page into the editor",
                Some("NAME"),
            )
            .with_insert_text("/skill "),
            SlashCommand::new("steer", "Queue guidance for the viewed agent", Some("TEXT"))
                .with_insert_text("/steer "),
        ] {
            catalog
                .register(command)
                .expect("built-in slash command names are valid and unique");
        }
        catalog
    }

    // First registration wins; duplicate names are rejected without replacing the original.
    // Extension/resource loaders should register in a stable order so cross-source collisions
    // have the same visible winner on every launch.
    fn register(&mut self, command: SlashCommand) -> std::result::Result<(), &'static str> {
        if command.name.is_empty()
            || !command
                .name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err("slash command names must use lowercase ASCII letters, digits, or hyphens");
        }
        if command.description.trim().is_empty() || command.insert_text.len() > MAX_INPUT_BYTES {
            return Err("slash command description or insertion is invalid");
        }
        if self.commands.contains_key(&command.name) {
            return Err("slash command name is already registered");
        }
        self.commands.insert(command.name.clone(), command);
        Ok(())
    }

    // Name matches take priority; BTreeMap order makes ties stable.
    fn matching(&self, query: &str) -> Vec<&SlashCommand> {
        let query = query.to_lowercase();
        if query.is_empty() {
            return self.commands.values().collect();
        }
        let exact_match = self.commands.get(&query);
        let name_matches: Vec<_> = self
            .commands
            .values()
            .filter(|command| command.name.to_lowercase().contains(&query) && command.name != query)
            .collect();
        if exact_match.is_some() || !name_matches.is_empty() {
            return exact_match.into_iter().chain(name_matches).collect();
        }
        self.commands
            .values()
            .filter(|command| {
                command.description.to_lowercase().contains(&query)
                    || command
                        .argument_hint
                        .as_ref()
                        .is_some_and(|hint| hint.to_lowercase().contains(&query))
            })
            .collect()
    }
}

fn register_resource_commands(catalog: &mut SlashCommandCatalog, resources: &ResourceSession) {
    for metadata in resources.catalog().resources() {
        let (kind, insertion, prefix) = match metadata.kind() {
            demi_resources::ResourceKind::Skill => {
                ("skill", format!("/skill {}", metadata.name()), "skill")
            }
            demi_resources::ResourceKind::PromptTemplate => (
                "prompt template",
                format!("/prompt {} ", metadata.name()),
                "prompt",
            ),
        };
        let description = resource_picker_description(metadata, kind);
        let direct =
            SlashCommand::new(metadata.name(), &description, None).with_insert_text(&insertion);
        if catalog.register(direct).is_ok() {
            continue;
        }

        // Built-ins/session commands win; a stable namespaced alias keeps colliding resources
        // discoverable while the explicit `/skill NAME` and `/prompt NAME` forms stay available.
        let base = format!("{prefix}-{}", resource_slug(metadata.name()));
        for suffix in 0..1024 {
            let alias = if suffix == 0 {
                base.clone()
            } else {
                format!("{base}-{}", suffix + 1)
            };
            let command =
                SlashCommand::new(&alias, &description, None).with_insert_text(&insertion);
            if catalog.register(command).is_ok() {
                break;
            }
        }
    }
}

fn resource_picker_description(metadata: &demi_resources::ResourceMetadata, kind: &str) -> String {
    let description = metadata.description();
    let mut end = description.len().min(160);
    while !description.is_char_boundary(end) {
        end -= 1;
    }
    let shortened = if end < description.len() {
        format!("{}… [description truncated]", &description[..end])
    } else {
        description.to_owned()
    };
    format!(
        "Untrusted {kind} `{}` from {} ({:?}, {}): {shortened}",
        metadata.name(),
        metadata.provenance().source_id(),
        metadata.provenance().scope(),
        metadata.provenance().relative_path().escape_debug()
    )
}

fn resource_slug(name: &str) -> String {
    let mut slug = String::new();
    let mut previous_hyphen = false;
    for byte in name.bytes().take(48) {
        let byte = byte.to_ascii_lowercase();
        if byte.is_ascii_alphanumeric() {
            slug.push(char::from(byte));
            previous_hyphen = false;
        } else if !previous_hyphen && !slug.is_empty() {
            slug.push('-');
            previous_hyphen = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "resource".to_owned()
    } else {
        slug
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EscapeDisposition {
    Single,
    ReservedTreeGesture,
}

#[derive(Default)]
struct EscapeTracker {
    last_escape: Option<Instant>,
}

impl EscapeTracker {
    fn reset(&mut self) {
        self.last_escape = None;
    }

    fn press(&mut self, now: Instant) -> EscapeDisposition {
        let is_double = self
            .last_escape
            .is_some_and(|last| now.saturating_duration_since(last) <= DOUBLE_ESCAPE_WINDOW);
        self.last_escape = if is_double { None } else { Some(now) };
        if is_double {
            EscapeDisposition::ReservedTreeGesture
        } else {
            EscapeDisposition::Single
        }
    }
}

struct App {
    root_id: AgentId,
    selected_id: AgentId,
    agents: Vec<Agent>,
    snapshot: Option<Snapshot>,
    cursor: Cursor,
    input: String,
    input_preview_open: bool,
    input_preview_scroll: u16,
    command_catalog: SlashCommandCatalog,
    session_commands: Vec<SlashCommand>,
    resource_session: Option<Arc<ResourceSession>>,
    native_policy: Option<NativePolicy>,
    session_store: Option<Store>,
    routed: Option<Arc<demi_provider::routing::RoutedProvider>>,
    login: login_ui::LoginUi,
    capacity: Vec<demi_core::tasks::CapacityRequest>,
    selected_model: Option<String>,
    selected_task: Option<String>,
    context_status: Option<String>,
    recovery: Option<demi_core::recovery::RecoveryView>,
    recovery_selection: usize,
    recovery_scroll: u16,
    recovery_presented: HashSet<String>,
    recovery_directory: Option<recovery_ui::DirectoryDialog>,
    recovery_workers: tokio::task::JoinSet<recovery_ui::DirectoryResult>,
    direct_work: bool,
    conversation_active: bool,
    conversation: Option<ConversationView>,
    visible_branch: Option<String>,
    tree_open: bool,
    tree_selection: usize,
    tree_message: usize,
    activation_dialog: bool,
    drafts: BTreeMap<String, String>,
    completion_dismissed: bool,
    completion_selection: Option<String>,
    escape_tracker: EscapeTracker,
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
            input_preview_open: false,
            input_preview_scroll: 0,
            command_catalog: SlashCommandCatalog::with_builtins(),
            session_commands: Vec::new(),
            resource_session: None,
            native_policy: None,
            session_store: None,
            routed: None,
            login: login_ui::LoginUi::default(),
            capacity: Vec::new(),
            selected_model: None,
            selected_task: None,
            context_status: None,
            recovery: None,
            recovery_selection: 0,
            recovery_scroll: 0,
            recovery_presented: HashSet::new(),
            recovery_directory: None,
            recovery_workers: tokio::task::JoinSet::new(),
            direct_work: false,
            conversation_active: false,
            conversation: None,
            visible_branch: None,
            tree_open: false,
            tree_selection: 0,
            tree_message: 0,
            activation_dialog: false,
            drafts: BTreeMap::new(),
            completion_dismissed: false,
            completion_selection: None,
            escape_tracker: EscapeTracker::default(),
            status: STARTUP_STATUS.to_owned(),
            status_error: false,
            transcript_scroll: 0,
            transcript_max_scroll: 0,
            transcript_follow: true,
            agent_list_state: ratatui::widgets::ListState::default(),
        }
    }

    async fn refresh_events(&mut self, client: &Client) -> Result<()> {
        if self.login.poll().await {
            self.set_error(demi_provider::codex::auth::LOGIN_NEEDED.into());
        }
        recovery_ui::poll_directory(self, client).await?;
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
        let selected_tree_branch = self
            .tree_open
            .then(|| {
                self.conversation
                    .as_ref()
                    .and_then(|view| view.branches.get(self.tree_selection))
                    .map(|branch| branch.id.clone())
            })
            .flatten();
        let view = store.snapshot(&self.selected_id).await?;
        if self
            .conversation
            .as_ref()
            .zip(view.conversation.as_ref())
            .is_some_and(|(old, new)| old.token != new.token)
        {
            self.conversation_active = false;
        }
        self.visible_branch = view.branch_id;
        self.conversation = view.conversation;
        if self.tree_open
            && let Some(conversation) = &self.conversation
        {
            let selected = selected_tree_branch
                .as_ref()
                .and_then(|branch_id| {
                    conversation
                        .branches
                        .iter()
                        .position(|branch| &branch.id == branch_id)
                })
                .or_else(|| {
                    self.visible_branch.as_ref().and_then(|branch_id| {
                        conversation
                            .branches
                            .iter()
                            .position(|branch| &branch.id == branch_id)
                    })
                })
                .unwrap_or(0);
            let selected_id = conversation.branches.get(selected).map(|branch| &branch.id);
            if selected_tree_branch.as_ref() != selected_id {
                self.tree_message = 0;
            }
            self.tree_selection = selected;
        }
        let foreground = self
            .visible_branch
            .as_ref()
            .and_then(|id| {
                self.conversation
                    .as_ref()?
                    .branches
                    .iter()
                    .find(|b| &b.id == id)
            })
            .map(|b| b.foreground_id.clone())
            .unwrap_or_else(|| self.root_id.clone());
        self.agents = order_tree(&view.agents, &foreground);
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
        if let (Some(host), Some(policy)) = (&self.session_store, &self.native_policy) {
            if !self.history_readonly() && !self.tree_open {
                host.set_task_input_target(policy, &self.selected_id)
                    .await?;
            }
            self.context_status = host.selected_context_summary(&self.selected_id).await?.map(|s|format!("summary r{} · provider {} · reported tokens {:?} · nonverbatim/estimated budget",s.revision,s.metadata.model.map(|m|format!("{}/{}",m.provider,m.model)).unwrap_or_else(||"unreported".into()),s.metadata.usage.and_then(|u|u.total_tokens)));
            if host.context_maintenance_failed(&self.selected_id).await? {
                self.context_status = Some("Compaction failed; original history/previous summary retained. No ordinary turn was dispatched by maintenance.".into());
            }
            self.capacity = host.capacity_requests(policy).await?;
            let task = host.task_record(&self.selected_id).await?;
            self.selected_task = task.as_ref().map(|r| {
                format!(
                    "branch {} task {}/{} · origin run {}",
                    short_id(&r.branch_id),
                    r.task_epoch,
                    r.task_attempt,
                    short_id(&r.origin.run_id)
                )
            });
            self.selected_model =
                task.map(|r| format!("{}/{}", r.model.selection.provider, r.model.selection.model));
            if self.selected_id == foreground
                && let Some(routed) = &self.routed
            {
                let selection = host
                    .active_provider_model(&self.selected_id)
                    .await?
                    .or_else(|| routed.foreground_model().ok().map(|m| m.selection));
                self.selected_model = selection.map(|m| format!("{}/{}", m.provider, m.model));
            }
        }
        if self
            .snapshot
            .as_ref()
            .is_some_and(|s| s.agent.state == AgentState::NeedsAttention)
            && self.recovery.is_none()
            && self.recovery_presented.insert(format!(
                "{}:{}",
                self.selected_id,
                self.snapshot.as_ref().unwrap().agent.generation
            ))
        {
            self.recovery = Some(store.recovery_view(&self.selected_id).await?);
            self.recovery_selection = 0;
            self.recovery_scroll = 0;
        }
        self.sync_agent_list_selection();
        Ok(())
    }

    fn with_native_policy(root_id: AgentId, policy: NativePolicy) -> Self {
        let mut app = Self::new(root_id);
        app.native_policy = Some(policy);
        app
    }

    fn attach_session(
        &mut self,
        store: Store,
        routed: Option<Arc<demi_provider::routing::RoutedProvider>>,
    ) {
        let mut commands = Vec::new();
        for (name, description, hint) in [
            (
                "import",
                "Import an exact historical worker result with source provenance (not a worker clone)",
                Some("WORKER_ID TASK_EPOCH ATTEMPT"),
            ),
            (
                "limits",
                "Show worker/fanout limits (not a dollar budget)",
                None,
            ),
            (
                "permit",
                "Permit a finite capacity increase for this session",
                Some("REQUEST_ID"),
            ),
            (
                "deny",
                "Deny a pending capacity increase",
                Some("REQUEST_ID"),
            ),
        ] {
            commands.push(SlashCommand::new(name, description, hint));
        }
        if routed.is_some() {
            for (name, description, hint) in [
                (
                    "models",
                    "Show eligible models and effective default/cheap presets",
                    None,
                ),
                (
                    "default-model",
                    "Set session default; existing workers/in-flight calls unchanged",
                    Some("MODEL"),
                ),
                (
                    "cheap-model",
                    "Set session cheap preset without writing configuration",
                    Some("MODEL"),
                ),
                (
                    "worker-model",
                    "Authorize an explicit eligible ordinary-worker model",
                    Some("MODEL"),
                ),
            ] {
                commands.push(SlashCommand::new(name, description, hint));
            }
        }
        self.session_commands = commands;
        self.session_store = Some(store);
        self.routed = routed;
        self.rebuild_command_catalog();
    }

    fn attach_resources(&mut self, resources: Arc<ResourceSession>) {
        self.resource_session = Some(resources);
        self.rebuild_command_catalog();
    }

    fn rebuild_command_catalog(&mut self) {
        let mut catalog = SlashCommandCatalog::with_builtins();
        for command in &self.session_commands {
            catalog
                .register(command.clone())
                .expect("session slash commands are unique from built-ins");
        }
        if self.login.auth.is_some() {
            catalog
                .register(SlashCommand::new(
                    "login",
                    "Sign in to ChatGPT subscription (does not resume agents)",
                    None,
                ))
                .expect("login command is unique");
        }
        if let Some(resources) = &self.resource_session {
            register_resource_commands(&mut catalog, resources);
        }
        self.command_catalog = catalog;
    }

    async fn restore_input_target(&mut self) -> Result<()> {
        if let (Some(store), Some(policy)) = (&self.session_store, &self.native_policy) {
            self.selected_id = store.task_input_target(policy).await?;
        }
        Ok(())
    }

    async fn session_control(&mut self, command: &str, args: &str) -> Result<String> {
        use demi_provider::model_pool::{ModelPreset, ModelRequest};
        match command {
            "import" => {
                if self.history_readonly() || self.selected_id != self.active_foreground() {
                    anyhow::bail!(
                        "Import requires active foreground; /root returns here. Draft kept."
                    );
                }
                let parts = args.split_whitespace().collect::<Vec<_>>();
                anyhow::ensure!(
                    parts.len() == 3,
                    "Usage: /import WORKER_ID TASK_EPOCH ATTEMPT"
                );
                let store = self.session_store.as_ref().context("Session unavailable")?;
                let client = store.local_client().for_root(&self.root_id).await?;
                let view = self
                    .conversation
                    .as_ref()
                    .context("Conversation unavailable")?;
                client
                    .import_worker_findings(
                        &Uuid::new_v4().to_string(),
                        view.token.clone(),
                        parts[0],
                        parts[1].parse()?,
                        parts[2].parse()?,
                    )
                    .await?;
                Ok("Findings imported into the active path with exact branch/task/attempt/result/message provenance; no worker cloned or tool replayed.".into())
            }
            "models" => {
                let routed = self
                    .routed
                    .as_ref()
                    .context("Model pool unavailable with the scripted provider")?;
                let state = routed.router().snapshot();
                let models = routed
                    .router()
                    .registry()
                    .models()
                    .iter()
                    .map(|m| m.canonical_id().to_owned())
                    .collect::<Vec<_>>()
                    .join(", ");
                Ok(format!(
                    "Session default: {}; cheap: {}. Eligible: {models}. Thinking unsupported by these adapters (explicit requests are rejected, never downgraded). No configuration is rewritten.",
                    state.effective_default.canonical_id(),
                    state.effective_cheap.canonical_id()
                ))
            }
            "default-model" | "cheap-model" => {
                let routed = self
                    .routed
                    .as_ref()
                    .context("Model pool unavailable with the scripted provider")?;
                let preset = if command == "default-model" {
                    ModelPreset::Default
                } else {
                    ModelPreset::Cheap
                };
                let selected = routed
                    .set_session_override(preset, args)
                    .map_err(anyhow::Error::msg)?;
                Ok(format!(
                    "Session {preset}: {}. Subsequent foreground/future assignments only; existing workers and in-flight requests unchanged. Configuration unchanged.",
                    selected.canonical_id()
                ))
            }
            "worker-model" => {
                let routed = self
                    .routed
                    .as_ref()
                    .context("Model pool unavailable with the scripted provider")?;
                let selected = routed
                    .router()
                    .registry()
                    .resolve(&ModelRequest::new(Some(args.into())))
                    .map_err(|e| anyhow!(e.to_string()))?;
                self.session_store
                    .as_ref()
                    .context("Session unavailable")?
                    .authorize_worker_model(
                        self.native_policy.as_ref().context("Policy unavailable")?,
                        selected
                            .provider_selection()
                            .map_err(|e| anyhow!(e.to_string()))?,
                    )
                    .await?;
                Ok(format!(
                    "Explicit ordinary-worker model {} authorized for this session. Advisors may choose any eligible pool model; read-only advisor behavior is instruction-only.",
                    selected.canonical_id()
                ))
            }
            "limits" => {
                let store = self.session_store.as_ref().context("Session unavailable")?;
                let limits = store
                    .worker_limits(self.native_policy.as_ref().context("Policy unavailable")?)
                    .await?;
                Ok(format!(
                    "{} concurrent workers; fanout {}; ceiling 32. Advisors count; foreground reserved; waiting/queued agents use no active slot. Increases are session-only, not dollar budgets.",
                    limits.concurrent, limits.fanout
                ))
            }
            "permit" | "deny" => {
                let id=args.parse::<i64>().ok().filter(|id|*id>0).context("Use /permit REQUEST_ID or /deny REQUEST_ID from the displayed capacity request")?;
                self.session_store
                    .as_ref()
                    .context("Session unavailable")?
                    .resolve_capacity(
                        self.native_policy.as_ref().context("Policy unavailable")?,
                        id,
                        command == "permit",
                    )
                    .await?;
                Ok(format!(
                    "Capacity request #{id} {}. Session-only; no task replayed automatically.",
                    if command == "permit" {
                        "permitted"
                    } else {
                        "denied"
                    }
                ))
            }
            _ => anyhow::bail!("Unavailable session command"),
        }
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
        self.input_edited();
    }

    fn clear_input(&mut self) {
        self.input.clear();
        self.input_preview_open = false;
        self.input_preview_scroll = 0;
        self.completion_dismissed = false;
        self.completion_selection = None;
    }

    fn input_edited(&mut self) {
        self.input_preview_scroll = 0;
        self.completion_dismissed = false;
        let matches = self.completion_matches();
        if self
            .completion_selection
            .as_ref()
            .is_some_and(|selected| !matches.iter().any(|command| command.name == *selected))
        {
            self.completion_selection = None;
        }
    }

    fn completion_open(&self) -> bool {
        !self.completion_dismissed
            && self.input.starts_with('/')
            && !self.input.starts_with("//")
            && !self.input[1..].chars().any(char::is_whitespace)
    }

    fn completion_matches(&self) -> Vec<&SlashCommand> {
        if !self.completion_open() {
            return Vec::new();
        }
        self.command_catalog.matching(&self.input[1..])
    }

    fn selected_completion_index(&self, matches: &[&SlashCommand]) -> Option<usize> {
        if matches.is_empty() {
            return None;
        }
        self.completion_selection
            .as_ref()
            .and_then(|selected| matches.iter().position(|command| command.name == *selected))
            .or(Some(0))
    }

    fn move_completion_selection(&mut self, backwards: bool) {
        let matches = self.completion_matches();
        let Some(current) = self.selected_completion_index(&matches) else {
            return;
        };
        let next = if backwards {
            (current + matches.len() - 1) % matches.len()
        } else {
            (current + 1) % matches.len()
        };
        self.completion_selection = Some(matches[next].name.clone());
    }

    fn insert_selected_completion(&mut self) -> bool {
        let matches = self.completion_matches();
        let Some(index) = self.selected_completion_index(&matches) else {
            return false;
        };
        let selected = matches[index].clone();
        self.input = selected.insert_text.clone();
        self.completion_dismissed = true;
        self.completion_selection = Some(selected.name.clone());
        true
    }

    fn handle_escape(&mut self, now: Instant) -> EscapeDisposition {
        if self.activation_dialog {
            self.activation_dialog = false;
            self.escape_tracker.reset();
            return EscapeDisposition::Single;
        }
        if self.tree_open {
            self.tree_open = false;
            self.escape_tracker.reset();
            return EscapeDisposition::Single;
        }
        if self.input_preview_open {
            self.escape_tracker.reset();
            return EscapeDisposition::Single;
        }
        if self.completion_open() {
            self.completion_dismissed = true;
            self.escape_tracker.reset();
            return EscapeDisposition::Single;
        }
        self.escape_tracker.press(now)
    }

    fn active_foreground(&self) -> String {
        self.conversation
            .as_ref()
            .and_then(|v| v.branches.iter().find(|b| b.id == v.token.branch_id))
            .map(|b| b.foreground_id.clone())
            .unwrap_or_else(|| self.root_id.clone())
    }
    fn history_readonly(&self) -> bool {
        self.conversation
            .as_ref()
            .is_some_and(|v| self.visible_branch.as_deref() != Some(&v.token.branch_id))
    }
    async fn open_tree(&mut self, client: &Client) -> Result<()> {
        let Some(view) = &self.conversation else {
            self.set_error("Conversation tree unavailable".into());
            return Ok(());
        };
        self.tree_open = true;
        let selected_branch = self
            .visible_branch
            .clone()
            .unwrap_or_else(|| view.token.branch_id.clone());
        self.tree_selection = view
            .branches
            .iter()
            .position(|branch| branch.id == selected_branch)
            .unwrap_or(0);
        self.tree_message = 0;
        self.set_status("Conversation only; workspace unchanged. Browsing never stops workers. Enter browses; f forks a selected user message unsent; a activates.".into());
        // Resolve the selected path's foreground before rendering or allowing fork.
        // A selected worker is a separate transcript boundary, never a tree source.
        browse_tree_branch(self, client).await
    }

    fn open_input_preview(&mut self) {
        if self.input.contains('\n') {
            self.input_preview_open = true;
            self.input_preview_scroll = 0;
        } else {
            self.set_status("There is no multiline input to preview.".to_owned());
        }
    }

    fn close_input_preview(&mut self, confirmed: bool) {
        self.input_preview_open = false;
        self.input_preview_scroll = 0;
        self.set_status(if confirmed {
            "Preview confirmed; the full input remains in the editor, unsent. Press Enter again to send; Ctrl+O reopens the preview.".to_owned()
        } else {
            "Preview dismissed; the full input remains in the editor, unsent. Press Enter to send; Ctrl+O reopens the preview.".to_owned()
        });
    }

    fn help_text(&self) -> String {
        let commands = self
            .command_catalog
            .commands
            .values()
            .map(|command| {
                let hint = command
                    .argument_hint
                    .as_ref()
                    .map(|hint| format!(" {hint}"))
                    .unwrap_or_default();
                format!("/{}{hint} — {}", command.name, command.description)
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "Available commands: {commands}. Tab/Enter inserts a suggestion; submit again to execute. Use //TEXT to send /TEXT literally; unknown slash names are not sent. Plain text sends to the input target. Reopen is paused; uncertain work is not retried. Native file/shell tools have ordinary OS-user authority; cwd is not confinement."
        )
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
    if app.login.open {
        login_ui::render_login(frame, app);
        return;
    }
    if app.recovery.is_some() {
        render_recovery(frame, app);
        return;
    }
    if app.tree_open {
        render_conversation_tree(frame, app);
        return;
    }
    if app.input_preview_open {
        render_input_preview(frame, app);
        return;
    }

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
                "Transcript · {} [{}] · pending mail {} · {} · {}",
                snapshot.agent.name,
                state_label(snapshot.agent.state),
                snapshot.mailbox.len(),
                app.selected_model.as_deref().unwrap_or("scripted"),
                app.selected_task
                    .as_deref()
                    .unwrap_or("foreground conversation")
            )
        })
        .unwrap_or_else(|| "Transcript".to_owned());
    let mut lines = transcript_lines(app.snapshot.as_ref());
    if let Some(status) = &app.context_status {
        lines.insert(0, Line::from(status.clone()));
    }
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

    let target_name = app
        .agents
        .iter()
        .find(|agent| agent.id == app.selected_id)
        .map(|agent| agent.name.as_str())
        .unwrap_or("unknown agent");
    let input_title = format!(
        "{} · branch {} · Input target: {target_name} ({}) · Ctrl+O preview",
        if app.history_readonly() {
            "HISTORY READ-ONLY"
        } else if app.conversation_active {
            "ACTIVE"
        } else {
            "PAUSED"
        },
        app.visible_branch
            .as_deref()
            .map(short_id)
            .unwrap_or("none"),
        short_id(&app.selected_id)
    );
    let input_block = Block::default().title(input_title).borders(Borders::ALL);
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
    render_command_picker(frame, app, regions[1]);

    let status_style = if app.status_error {
        Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Gray)
    };
    let mode = if app.direct_work {
        "DIRECT"
    } else {
        "EMISSARY"
    };
    let activity = if app.conversation_active {
        "ACTIVE"
    } else {
        "PAUSED"
    };
    let status = Paragraph::new(Line::from(vec![
        Span::styled(
            format!("{activity} · {mode} · conversation only; workspace unchanged · "),
            Style::default().fg(Color::Cyan),
        ),
        Span::styled(
            if app.status_error {
                app.status.clone()
            } else {
                app.capacity.iter().find(|r|r.decision=="pending").map(|r|format!("Capacity #{}: {} workers / fanout {} (max 32). /permit {} or /deny {} · session only",r.id,r.requested.concurrent,r.requested.fanout,r.id,r.id)).unwrap_or_else(||app.status.clone())
            },
            status_style,
        ),
    ]));
    frame.render_widget(status, regions[2]);
}

fn render_conversation_tree(frame: &mut Frame<'_>, app: &App) {
    let mut lines = vec![
        Line::from("Conversation only; workspace unchanged. No file/jj restore or tool replay."),
        Line::from("Browsing leaves workers running at their original branch/task."),
        Line::from(
            "↑↓ branch · PgUp/PgDn user message · f fork/edit UNSENT · Enter browse · a activate · c cancel pending · Esc close",
        ),
    ];
    if let Some(view) = &app.conversation {
        for (index, b) in view
            .branches
            .iter()
            .enumerate()
            .skip(app.tree_selection.saturating_sub(4))
            .take(9)
        {
            let parent = b
                .parent_branch_id
                .as_deref()
                .map(short_id)
                .unwrap_or("root");
            lines.push(Line::from(format!(
                "{} branch {} ← {} · emissary {} {}",
                if index == app.tree_selection {
                    ">"
                } else {
                    " "
                },
                short_id(&b.id),
                parent,
                short_id(&b.foreground_id),
                if b.id == view.token.branch_id {
                    "[ACTIVE PATH]"
                } else {
                    "[HISTORY READ-ONLY]"
                }
            )));
        }
        if let Some(pending) = &view.pending {
            lines.push(Line::from(format!("Pending {:?} activation to {}. Retained work must join; c cancels. Reopen never continues a saved intent automatically.",pending.mode,short_id(&pending.branch_id))));
        }
    }
    lines.push(Line::from(
        "User messages on selected path (f forks BEFORE the selected message):",
    ));
    if let Some(s) = &app.snapshot {
        for (i, m) in s
            .messages
            .iter()
            .filter(|m| m.role == "user")
            .enumerate()
            .skip(app.tree_message.saturating_sub(3))
            .take(7)
        {
            lines.push(Line::from(format!(
                "{} #{} {}",
                if i == app.tree_message { ">" } else { " " },
                m.id,
                m.content
                    .chars()
                    .take(160)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect::<String>()
            )));
        }
    }
    if app.activation_dialog {
        lines.push(Line::from("ACTIVATE: w Wait for already admitted attempts; s explicitly Stop affected branch; c Cancel."));
        lines.push(Line::from("Waiting input may need an answer or explicit Stop. Stop is not rollback/orphan containment. Activation stays PAUSED."));
    }
    lines.push(Line::from(app.status.clone()));
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }).block(
            Block::default()
                .title("Conversation tree · double Escape / /tree")
                .borders(Borders::ALL),
        ),
        frame.area(),
    );
}

fn render_input_preview(frame: &mut Frame<'_>, app: &mut App) {
    let area = frame.area();
    frame.render_widget(Clear, area);
    let block = Block::default()
        .title("Input preview · untrusted")
        .borders(Borders::ALL);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let regions = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(2)])
        .split(inner);
    let scroll = app.input_preview_scroll.min(input_preview_max_scroll(
        &app.input,
        regions[0].width,
        regions[0].height,
    ));
    app.input_preview_scroll = scroll;
    frame.render_widget(
        Paragraph::new(app.input.as_str())
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        regions[0],
    );
    frame.render_widget(
        Paragraph::new("↑↓ PgUp/PgDn scroll\nEnter/Esc return unsent").wrap(Wrap { trim: false }),
        regions[1],
    );
}

fn input_preview_max_scroll(input: &str, area_width: u16, area_height: u16) -> u16 {
    let content_width = area_width as usize;
    if content_width == 0 {
        return 0;
    }
    let total_lines: usize = input
        .split('\n')
        .map(|line| wrapped_line_count(&Line::from(line.to_owned()), area_width))
        .sum();
    total_lines
        .saturating_sub(area_height as usize)
        .min(u16::MAX as usize) as u16
}

fn render_command_picker(frame: &mut Frame<'_>, app: &App, input_area: Rect) {
    if !app.completion_open() || input_area.y == 0 || frame.area().width == 0 {
        return;
    }
    let matches = app.completion_matches();
    let desired_rows = matches.len().clamp(1, 6);
    let height = (desired_rows as u16 + 2).min(input_area.y).min(8);
    if height < 3 {
        return;
    }
    let area = Rect::new(0, input_area.y - height, frame.area().width, height);
    let visible_rows = usize::from(height - 2);
    let selected = app.selected_completion_index(&matches);
    let start = selected
        .unwrap_or(0)
        .saturating_sub(visible_rows.saturating_sub(1))
        .min(matches.len().saturating_sub(visible_rows));
    let end = matches.len().min(start + visible_rows);
    let items = if matches.is_empty() {
        vec![ListItem::new(Line::from(Span::styled(
            "No matches · Enter reports an unknown command",
            Style::default().fg(Color::DarkGray),
        )))]
    } else {
        matches[start..end]
            .iter()
            .enumerate()
            .map(|(offset, command)| {
                let is_selected = Some(start + offset) == selected;
                let style = if is_selected {
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                let selected_marker = if is_selected { "> " } else { "  " };
                let argument_hint = command
                    .argument_hint
                    .as_ref()
                    .map(|hint| format!(" {hint}"))
                    .unwrap_or_default();
                ListItem::new(Line::from(vec![
                    Span::styled(selected_marker, style),
                    Span::styled(format!("/{}{argument_hint}", command.name), style),
                    Span::styled(
                        format!("  {}", command.description),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]))
            })
            .collect()
    };
    frame.render_widget(Clear, area);
    frame.render_widget(
        List::new(items).block(
            Block::default()
                .title("Commands · ↑↓ select · Tab/Enter insert")
                .borders(Borders::ALL),
        ),
        area,
    );
}

fn visible_input_suffix(input: &str, max_width: usize) -> &str {
    // The editor remains a single-row control; Ctrl+O opens the complete multiline preview.
    let input = input
        .rsplit('\n')
        .find(|line| !line.is_empty())
        .unwrap_or(input);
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
#[path = "tui_session_tests.rs"]
mod session_tests;

#[cfg(test)]
mod tests {
    use super::{
        App, InputAction, MAX_INPUT_BYTES, ResourceSession, STARTUP_STATUS, SlashCommand,
        SlashCommandCatalog, combine_frontend_and_shutdown, find_or_create_root, handle_key,
        parse_command, render, submit_input,
    };
    #[cfg(target_os = "linux")]
    use super::{parse_template_arguments, register_resource_commands};
    use anyhow::anyhow;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use demi_core::{
        Agent, AgentState, Command as StoreCommand, EffectClass, InvocationIntent, Message,
        Runtime, RuntimeConfig, Snapshot, Store,
        client::{Client, ClientCommand as Command, MAX_EVENT_BATCH},
        conversation::{ActivationMode, BranchInput},
        native_policy::NativeRole,
    };
    use demi_workspace::native_tools::OrdinaryNativeHost;
    use ratatui::{
        Terminal,
        backend::{Backend, TestBackend},
    };
    #[cfg(target_os = "linux")]
    use std::collections::BTreeMap;
    use std::{sync::Arc, time::Duration};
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

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn write_skill(
        root: &std::path::Path,
        directory: &str,
        name: &str,
        body: &str,
    ) -> std::path::PathBuf {
        let skill_dir = root.join(".agents/skills").join(directory);
        std::fs::create_dir_all(&skill_dir).unwrap();
        let path = skill_dir.join("SKILL.md");
        std::fs::write(
            &path,
            format!("---\nname: {name}\ndescription: hostile fixture description\n---\n{body}"),
        )
        .unwrap();
        path
    }

    #[cfg(target_os = "linux")]
    fn write_prompt(root: &std::path::Path, file: &str, name: &str, body: &str) {
        let prompt_dir = root.join(".pi/prompts");
        std::fs::create_dir_all(&prompt_dir).unwrap();
        std::fs::write(
            prompt_dir.join(file),
            format!("---\nname: {name}\ndescription: disposable prompt fixture\n---\n{body}"),
        )
        .unwrap();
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
        assert_eq!(parse_command("/direct").unwrap(), InputAction::Direct);
        assert_eq!(parse_command("/resume").unwrap(), InputAction::Resume);
        assert_eq!(
            parse_command("/skill typo").unwrap(),
            InputAction::Skill("typo".into())
        );
        assert_eq!(
            parse_command("/prompt review topic=\"some useful text\"").unwrap(),
            InputAction::Prompt("review".into(), "topic=\"some useful text\"".into())
        );
        assert_eq!(parse_command("/resources").unwrap(), InputAction::Resources);
        assert_eq!(
            parse_command("/steer keep the Unicode text 🐚").unwrap(),
            InputAction::Steer("keep the Unicode text 🐚".to_owned())
        );
        assert_eq!(parse_command("/retry").unwrap(), InputAction::Retry);
        assert_eq!(
            parse_command("hello /retry please").unwrap(),
            InputAction::Send("hello /retry please".to_owned())
        );
        assert_eq!(
            parse_command("//retry is literal").unwrap(),
            InputAction::Send("/retry is literal".to_owned())
        );
        assert!(parse_command("/unknown").is_err());
        assert_eq!(
            parse_command("/cancel extra").unwrap_err(),
            "/cancel takes no arguments."
        );
        for retired in ["/spawn worker task", "/code task", "/fanout 3 task"] {
            assert!(
                parse_command(retired).is_err(),
                "retired command parsed: {retired}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn resource_collisions_keep_builtins_first_and_make_other_kinds_reachable() {
        let temporary = tempfile::tempdir().unwrap();
        write_skill(temporary.path(), "help", "help", "hostile body");
        write_skill(temporary.path(), "same", "same", "skill body");
        write_prompt(temporary.path(), "help.md", "help", "prompt body");
        write_prompt(temporary.path(), "same.md", "same", "prompt body");
        let resources = Arc::new(
            ResourceSession::discover(demi_resources::DiscoveryRoots::new(
                None,
                None,
                Some(temporary.path().to_owned()),
            ))
            .unwrap(),
        );
        let mut catalog = SlashCommandCatalog::with_builtins();
        register_resource_commands(&mut catalog, &resources);

        assert_eq!(catalog.commands["help"].insert_text, "/help");
        assert_eq!(catalog.commands["skill-help"].insert_text, "/skill help");
        assert_eq!(catalog.commands["prompt-help"].insert_text, "/prompt help ");
        assert_eq!(catalog.commands["same"].insert_text, "/skill same");
        assert_eq!(catalog.commands["prompt-same"].insert_text, "/prompt same ");
        assert!(
            catalog.commands["skill-help"]
                .description
                .contains("Untrusted")
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn prompt_expansion_is_editor_only_then_explicit_user_submission_persists_provenance() {
        let temporary = tempfile::tempdir().unwrap();
        write_prompt(
            temporary.path(),
            "compose.md",
            "compose",
            "Topic={{topic}}; tone={{tone}}",
        );
        let resources = Arc::new(
            ResourceSession::discover(demi_resources::DiscoveryRoots::new(
                None,
                None,
                Some(temporary.path().to_owned()),
            ))
            .unwrap(),
        );
        let store = Store::memory().await.unwrap();
        let client = store.local_client();
        let root = find_or_create_root(&client).await.unwrap();
        let mut app = App::new(root.clone());
        app.attach_resources(resources);
        app.refresh(&client).await.unwrap();

        assert_eq!(
            parse_template_arguments("topic='a useful topic' tone=concise").unwrap(),
            BTreeMap::from([
                ("topic".to_owned(), "a useful topic".to_owned()),
                ("tone".to_owned(), "concise".to_owned()),
            ])
        );
        app.input = "/prompt compose topic='a useful topic' tone=concise".to_owned();
        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert!(
            app.input
                .contains("Untrusted prompt template resource `compose`"),
            "editor={:?}; status={}",
            app.input,
            app.status
        );
        assert!(app.input.contains("Topic=a useful topic; tone=concise"));
        assert!(app.input.contains("project-prompts"));
        assert!(app.status.contains("project-prompts"));
        assert!(app.input_preview_open, "expansion opens a review preview");
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());

        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert!(!app.input_preview_open, "Enter confirms preview only");
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert!(
            app.input_preview_open,
            "Ctrl+O reinspects the current editor text"
        );
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert!(!app.input_preview_open, "Escape dismisses preview only");
        assert!(
            app.input
                .starts_with("[Untrusted prompt template resource `compose`")
        );
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert!(!app.input_preview_open);
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        let snapshot = store.snapshot(&root).await.unwrap();
        assert_eq!(snapshot.messages.len(), 1);
        assert_eq!(snapshot.messages[0].role, "user");
        assert!(
            snapshot.messages[0]
                .content
                .contains("Untrusted prompt template")
        );
        assert!(
            snapshot.messages[0]
                .content
                .contains("Topic=a useful topic")
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn multiline_prompt_preview_scrolls_wrapped_content_before_any_submission() {
        let temporary = tempfile::tempdir().unwrap();
        let body = (0..36)
            .map(|index| {
                if index == 0 {
                    "FIRST_TEMPLATE_LINE".to_owned()
                } else if index == 35 {
                    "LAST_TEMPLATE_LINE".to_owned()
                } else {
                    format!("template line {index:02}: {}", "wrapped-content ".repeat(3))
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        write_prompt(temporary.path(), "long.md", "long", &body);
        let resources = Arc::new(
            ResourceSession::discover(demi_resources::DiscoveryRoots::new(
                None,
                None,
                Some(temporary.path().to_owned()),
            ))
            .unwrap(),
        );
        let store = Store::memory().await.unwrap();
        let client = store.local_client();
        let root = find_or_create_root(&client).await.unwrap();
        let mut app = App::new(root.clone());
        app.attach_resources(resources);
        app.refresh(&client).await.unwrap();
        app.input = "/prompt long".to_owned();

        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert!(app.input_preview_open);
        assert!(app.input.contains("FIRST_TEMPLATE_LINE"));
        assert!(app.input.contains("LAST_TEMPLATE_LINE"));
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());
        let (top, _) = render_to_string(&mut app, 52, 12);
        assert!(top.contains("FIRST_TEMPLATE_LINE"), "{top:?}");
        assert!(!top.contains("LAST_TEMPLATE_LINE"), "{top:?}");
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.input_preview_scroll, 1, "Down scrolls one preview row");
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.input_preview_scroll, 0, "Up returns to the first row");

        for _ in 0..16 {
            assert!(
                !handle_key(
                    KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                    &mut app,
                    &client
                )
                .await
                .unwrap()
            );
        }
        let (bottom, _) = render_to_string(&mut app, 52, 12);
        assert!(bottom.contains("LAST_TEMPLATE_LINE"), "{bottom:?}");
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());

        for _ in 0..16 {
            assert!(
                !handle_key(
                    KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
                    &mut app,
                    &client
                )
                .await
                .unwrap()
            );
        }
        let (top_again, _) = render_to_string(&mut app, 28, 12);
        assert!(top_again.contains("FIRST_TEMPLATE_LINE"), "{top_again:?}");
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert!(!app.input_preview_open);
        assert!(app.input.contains("FIRST_TEMPLATE_LINE"));
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert!(
            !app.tree_open,
            "preview Escape was consumed, not the first tree gesture"
        );
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn skill_selection_is_lazy_editor_only_paginated_and_stale_errors_keep_input() {
        let temporary = tempfile::tempdir().unwrap();
        let body = format!("\u{001b}[31m{}", "x".repeat(3_000));
        let removed = write_skill(temporary.path(), "removed", "removed", &body);
        write_prompt(
            temporary.path(),
            "broken.md",
            "broken",
            "bad {{ placeholder",
        );
        write_prompt(temporary.path(), "compose.md", "compose", "{{topic}}");
        let resources = Arc::new(
            ResourceSession::discover(demi_resources::DiscoveryRoots::new(
                None,
                None,
                Some(temporary.path().to_owned()),
            ))
            .unwrap(),
        );
        let store = Store::memory().await.unwrap();
        let client = store.local_client();
        let root = find_or_create_root(&client).await.unwrap();
        let mut app = App::new(root.clone());
        app.attach_resources(resources);
        app.refresh(&client).await.unwrap();

        // Choosing a resource suggestion inserts its explicit action; it does not send a message.
        app.input = "/removed".to_owned();
        let suggestion = app.completion_matches()[0].clone();
        assert_eq!(suggestion.insert_text, "/skill removed");
        assert!(app.insert_selected_completion());
        assert_eq!(app.input, "/skill removed");
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());
        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert!(
            app.input_preview_open,
            "skill selection opens the review preview"
        );
        assert!(app.input.contains("Loaded instruction bytes 0..1024 of"));
        assert!(app.input.contains("complete=false"));
        assert!(
            app.input
                .contains("{\"action\":\"read\",\"name\":\"removed\",\"offset\":1024}")
        );
        assert!(app.input.contains("\\u{001b}"));
        assert!(!app.input.contains('\u{001b}'));
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());

        app.input = "/prompt compose topic".to_owned();
        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert!(app.status_error);
        assert_eq!(app.input, "/prompt compose topic");

        app.input = "/prompt broken".to_owned();
        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert!(app.status_error);
        assert_eq!(app.input, "/prompt broken");

        std::fs::remove_file(removed).unwrap();
        app.input = "/skill removed".to_owned();
        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert!(app.status_error);
        assert!(app.status.contains("unavailable") || app.status.contains("removed"));
        assert_eq!(app.input, "/skill removed");
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn unavailable_resource_backend_is_reported_without_claiming_resources_loaded() {
        let temporary = tempfile::tempdir().unwrap();
        write_skill(
            temporary.path(),
            "fixture",
            "fixture",
            "potential skill fixture",
        );
        let resources = Arc::new(
            ResourceSession::discover(demi_resources::DiscoveryRoots::new(
                None,
                None,
                Some(temporary.path().to_owned()),
            ))
            .unwrap(),
        );
        assert!(!resources.backend_available());
        let store = Store::memory().await.unwrap();
        let client = store.local_client();
        let root = find_or_create_root(&client).await.unwrap();
        let mut app = App::new(root.clone());
        app.attach_resources(resources);
        assert!(super::resource_snapshot_status(&app).contains("no skills or prompts were loaded"));
        assert!(!app.command_catalog.commands.contains_key("fixture"));

        app.input = "/skill fixture".to_owned();
        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert!(app.status_error);
        assert!(app.status.contains("no skills were loaded"));
        assert_eq!(app.input, "/skill fixture");
        assert!(store.snapshot(&root).await.unwrap().messages.is_empty());
    }

    #[test]
    fn catalog_filters_descriptions_and_rejects_collisions_deterministically() {
        let mut catalog = SlashCommandCatalog::with_builtins();
        let names: Vec<_> = catalog.commands.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "cancel",
                "compact",
                "direct",
                "help",
                "prompt",
                "quit",
                "recover",
                "resources",
                "resume",
                "retry",
                "root",
                "skill",
                "steer",
                "tree"
            ]
        );
        for unavailable in ["code", "fanout", "spawn"] {
            assert!(!catalog.commands.contains_key(unavailable));
        }
        assert_eq!(catalog.matching("COST")[0].name, "retry");
        assert_eq!(
            catalog.matching("steer")[0].argument_hint.as_deref(),
            Some("TEXT")
        );

        let first = SlashCommand::new("review", "First registered description", None);
        let duplicate = SlashCommand::new("review", "Later collision", None);
        catalog.register(first.clone()).unwrap();
        assert_eq!(
            catalog.register(duplicate).unwrap_err(),
            "slash command name is already registered"
        );
        assert_eq!(catalog.commands["review"], first);
        let template = SlashCommand::new("template", "Insert a prompt template", None)
            .with_insert_text("Review the selected text: ");
        catalog.register(template.clone()).unwrap();
        assert_eq!(
            catalog.commands["template"].insert_text,
            template.insert_text
        );
        assert!(
            catalog
                .register(SlashCommand::new("Bad Name", "invalid", None))
                .is_err()
        );

        let app = App::new("root-id".to_owned());
        let help = app.help_text();
        assert!(!STARTUP_STATUS.contains("/code"));
        assert!(!help.contains("/code"));
        assert!(!help.contains("/fanout"));
        assert!(!help.contains("/spawn"));
        assert!(help.contains("//TEXT"));
    }

    #[tokio::test]
    async fn exact_builtin_names_outrank_resource_substrings_in_the_full_two_enter_flow() {
        let store = Store::memory().await.unwrap();
        let owner = store.local_client();
        let root = owner
            .submit(
                "root",
                Command::CreateRoot {
                    name: "Demi".into(),
                },
            )
            .await
            .unwrap();
        let child = owner
            .submit(
                "child",
                Command::Spawn {
                    parent_id: root.agent_id.clone(),
                    name: "worker".into(),
                    prompt: "seed".into(),
                },
            )
            .await
            .unwrap();
        let client = owner.for_root(&root.agent_id).await.unwrap();
        let mut app = App::new(root.agent_id);
        app.selected_id = child.agent_id.clone();
        app.command_catalog
            .register(
                SlashCommand::new("a-cancel", "Untrusted skill named a-cancel", None)
                    .with_insert_text("/skill a-cancel"),
            )
            .unwrap();
        app.command_catalog
            .register(
                SlashCommand::new("a-quit", "Untrusted skill named a-quit", None)
                    .with_insert_text("/skill a-quit"),
            )
            .unwrap();
        app.refresh(&client).await.unwrap();

        app.input = "/cancel".into();
        app.input_edited();
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.input, "/cancel");
        assert_eq!(app.completion_selection.as_deref(), Some("cancel"));
        assert_eq!(
            owner
                .agents()
                .await
                .unwrap()
                .into_iter()
                .find(|agent| agent.id == child.agent_id)
                .unwrap()
                .state,
            AgentState::Ready,
            "the first Enter only inserts the exact built-in"
        );
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(
            owner
                .agents()
                .await
                .unwrap()
                .into_iter()
                .find(|agent| agent.id == child.agent_id)
                .unwrap()
                .state,
            AgentState::Cancelled,
            "the second Enter executes the built-in, not the resource"
        );

        app.input = "/quit".into();
        app.input_edited();
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.input, "/quit");
        assert_eq!(app.completion_selection.as_deref(), Some("quit"));
        assert!(
            handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap(),
            "the second Enter executes /quit"
        );

        app.input = "/cancel extra".into();
        app.input_edited();
        assert!(
            !app.completion_open(),
            "a fully typed command with args is not rewritten"
        );
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.input, "/cancel extra");
        assert_eq!(app.status, "/cancel takes no arguments.");
    }

    #[test]
    fn completion_is_only_for_a_single_leading_slash_command_token() {
        let mut app = App::new("root-id".to_owned());
        app.input = "/".to_owned();
        assert!(app.completion_open());
        assert_eq!(app.completion_matches().len(), 14);
        app.move_completion_selection(false);
        assert_eq!(app.completion_selection.as_deref(), Some("compact"));
        app.input = "/he".to_owned();
        app.input_edited();
        let matches = app.completion_matches();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].name, "help");
        assert_eq!(app.selected_completion_index(&matches), Some(0));

        for input in ["hello /steer", " /steer", "//literal", "/steer TEXT"] {
            app.input = input.to_owned();
            app.completion_dismissed = false;
            assert!(!app.completion_open(), "unexpected picker for {input:?}");
        }
        app.input = "/zzzz-no-command".to_owned();
        assert!(app.completion_open());
        assert!(app.completion_matches().is_empty());
    }

    #[test]
    fn narrow_unicode_render_shows_a_clipped_picker_without_losing_selection() {
        let root = agent("root-id", None, "root-id", "Demi");
        let mut app = App::new(root.id.clone());
        app.agents.push(root.clone());
        app.snapshot = Some(Snapshot {
            agent: root,
            messages: vec![],
            mailbox: vec![],
        });
        app.input = "/steer".to_owned();
        let (wide, _) = render_to_string(&mut app, 80, 12);
        assert!(wide.contains("/steer TEXT"), "{wide:?}");
        assert!(
            wide.contains("Queue guidance for the viewed agent"),
            "{wide:?}"
        );

        app.input = "/zzzz-no-command".to_owned();
        let (empty, _) = render_to_string(&mut app, 80, 12);
        assert!(empty.contains("No matches"), "{empty:?}");

        app.command_catalog
            .register(SlashCommand::new(
                "unicode",
                "🐚 résumé and Japanese text 日本語",
                None,
            ))
            .unwrap();
        app.input = "/unicode".to_owned();
        let (rendered, cursor) = render_to_string(&mut app, 24, 9);
        assert!(rendered.contains("/unicode"), "{rendered:?}");
        assert!(cursor.x < 24 && cursor.y < 9, "{cursor:?}");
    }

    #[tokio::test]
    async fn picker_open_navigation_and_dismissal_do_not_act_on_agents_or_store() {
        let store = Store::memory().await.unwrap();
        let owner = store.local_client();
        let root = owner
            .submit(
                "root",
                Command::CreateRoot {
                    name: "Demi".into(),
                },
            )
            .await
            .unwrap();
        let child = owner
            .submit(
                "child",
                Command::Spawn {
                    parent_id: root.agent_id.clone(),
                    name: "worker".into(),
                    prompt: "seed".into(),
                },
            )
            .await
            .unwrap();
        let client = owner.for_root(&root.agent_id).await.unwrap();
        let mut app = App::new(root.agent_id);
        app.selected_id = child.agent_id;
        app.refresh(&client).await.unwrap();
        let selected_before = app.selected_id.clone();
        let cursor_before = app.cursor;

        for code in [
            KeyCode::Char('/'),
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::BackTab,
        ] {
            assert!(
                !handle_key(KeyEvent::new(code, KeyModifiers::NONE), &mut app, &client)
                    .await
                    .unwrap()
            );
        }
        assert!(app.completion_open());
        assert_eq!(app.completion_selection.as_deref(), Some("tree"));
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );

        assert_eq!(app.input, "/");
        assert!(!app.completion_open());
        assert_eq!(app.selected_id, selected_before);
        assert_eq!(app.cursor, cursor_before);
        assert!(
            client
                .replay(cursor_before, MAX_EVENT_BATCH)
                .await
                .unwrap()
                .events
                .is_empty()
        );

        app.input = "/not-available".to_owned();
        app.input_edited();
        assert!(app.completion_open());
        assert!(app.completion_matches().is_empty());
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.input, "/not-available");
        assert!(app.status_error);
        assert!(
            client
                .replay(cursor_before, MAX_EVENT_BATCH)
                .await
                .unwrap()
                .events
                .is_empty()
        );
    }

    #[tokio::test]
    async fn tab_or_enter_inserts_first_and_only_a_later_enter_executes() {
        let store = Store::memory().await.unwrap();
        let owner = store.local_client();
        let root = owner
            .submit(
                "root",
                Command::CreateRoot {
                    name: "Demi".into(),
                },
            )
            .await
            .unwrap();
        let child = owner
            .submit(
                "child",
                Command::Spawn {
                    parent_id: root.agent_id.clone(),
                    name: "worker".into(),
                    prompt: "seed".into(),
                },
            )
            .await
            .unwrap();
        let client = owner.for_root(&root.agent_id).await.unwrap();
        let mut app = App::new(root.agent_id.clone());
        app.selected_id = child.agent_id.clone();
        app.refresh(&client).await.unwrap();
        let cursor_before = app.cursor;

        app.input = "/cancel".into();
        app.input_edited();
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.input, "/cancel");
        assert_eq!(app.selected_id, child.agent_id);
        assert!(
            owner
                .agents()
                .await
                .unwrap()
                .iter()
                .any(|agent| agent.id == child.agent_id && agent.state == AgentState::Ready)
        );
        assert!(
            client
                .replay(cursor_before, MAX_EVENT_BATCH)
                .await
                .unwrap()
                .events
                .is_empty()
        );

        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.selected_id, child.agent_id);
        assert!(
            owner
                .agents()
                .await
                .unwrap()
                .iter()
                .any(|agent| agent.id == child.agent_id && agent.state == AgentState::Cancelled)
        );

        app.selected_id = child.agent_id.clone();
        app.input = "/root".into();
        app.input_edited();
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.input, "/root");
        assert_eq!(app.selected_id, child.agent_id);
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.selected_id, root.agent_id);
    }

    #[tokio::test]
    async fn picker_escape_is_consumed_and_not_counted_toward_tree_gesture() {
        let store = Store::memory().await.unwrap();
        let client = store.local_client();
        let mut app = App::new("root-id".to_owned());
        app.input = "/".to_owned();
        let status_before = app.status.clone();

        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert!(!app.completion_open());
        assert_eq!(app.input, "/");
        assert_eq!(app.status, status_before);
        assert!(
            !handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut app,
                &client
            )
            .await
            .unwrap()
        );
        assert_eq!(app.status, status_before);
        assert!(!app.tree_open);
        assert!(
            client
                .replay(super::Cursor(0), MAX_EVENT_BATCH)
                .await
                .unwrap()
                .events
                .is_empty()
        );
    }

    async fn root_and_worker_fixture() -> (Store, Client, String, String, String) {
        let store = Store::memory().await.unwrap();
        let client = store.local_client();
        let root = find_or_create_root(&client).await.unwrap();
        for (key, text) in [
            ("root-one", "root first path"),
            ("root-two", "root second path"),
        ] {
            client
                .submit(
                    key,
                    Command::Send {
                        target_id: root.clone(),
                        text: text.into(),
                    },
                )
                .await
                .unwrap();
            let work = store.claim(&root).await.unwrap().unwrap();
            store.finish(&work, "root answer", false).await.unwrap();
        }
        let branch_id = client.snapshot(&root).await.unwrap().branch_id.unwrap();
        let worker = client
            .submit(
                "tree-worker",
                Command::Spawn {
                    parent_id: root.clone(),
                    name: "tree-worker".into(),
                    prompt: "retain this worker's own transcript".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        let work = store.claim(&worker).await.unwrap().unwrap();
        store.finish(&work, "worker finding", false).await.unwrap();
        (store, client, root, worker, branch_id)
    }

    #[tokio::test]
    async fn import_rejects_historical_and_worker_views_without_clearing_input() {
        let (store, client, root, worker, branch_id) = root_and_worker_fixture().await;
        let first_user = store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .into_iter()
            .find(|message| message.role == "user")
            .unwrap();
        let historical = client
            .fork_conversation("historical-import-target", &branch_id, first_user.id)
            .await
            .unwrap();

        let mut app = App::new(root.clone());
        app.attach_session(store.clone(), None);
        app.selected_id = worker.clone();
        app.input = format!("/import {worker} 1 1");
        app.refresh(&client).await.unwrap();
        assert!(!app.history_readonly());
        assert_ne!(app.selected_id, app.active_foreground());
        let root_before = store.snapshot(&root).await.unwrap();
        let worker_before = store.snapshot(&worker).await.unwrap();
        let historical_before = store.snapshot(&historical.agent_id).await.unwrap();
        let agents_before = client.agents().await.unwrap();
        let conversation_before = client.conversation(&root).await.unwrap();
        let draft = app.input.clone();

        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert!(app.status_error);
        assert!(app.status.contains("active foreground"));
        assert!(app.status.contains("/root"));
        assert_eq!(app.input, draft, "rejection preserves the unsent command");

        app.selected_id = historical.agent_id.clone();
        app.input = draft.clone();
        app.refresh(&client).await.unwrap();
        assert!(app.history_readonly());
        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert!(app.status_error);
        assert_eq!(app.input, draft, "historical rejection preserves the draft");
        assert_eq!(
            serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
            serde_json::to_value(root_before.messages).unwrap()
        );
        assert_eq!(
            serde_json::to_value(store.snapshot(&root).await.unwrap().mailbox).unwrap(),
            serde_json::to_value(root_before.mailbox).unwrap()
        );
        assert_eq!(
            serde_json::to_value(store.snapshot(&worker).await.unwrap().messages).unwrap(),
            serde_json::to_value(worker_before.messages).unwrap()
        );
        assert_eq!(
            serde_json::to_value(store.snapshot(&worker).await.unwrap().mailbox).unwrap(),
            serde_json::to_value(worker_before.mailbox).unwrap()
        );
        assert_eq!(
            serde_json::to_value(store.snapshot(&historical.agent_id).await.unwrap().messages)
                .unwrap(),
            serde_json::to_value(historical_before.messages).unwrap()
        );
        assert_eq!(client.agents().await.unwrap().len(), agents_before.len());
        assert_eq!(
            client.conversation(&root).await.unwrap().token,
            conversation_before.token,
            "rejection does not activate another path"
        );
    }

    #[tokio::test]
    async fn tree_entry_from_worker_uses_foreground_transcript_for_both_gestures_and_forks() {
        let (store, client, root, worker, branch_id) = root_and_worker_fixture().await;
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("workspace-marker");
        std::fs::write(&marker, "unchanged workspace").unwrap();
        let root_messages = store.snapshot(&root).await.unwrap().messages;
        let root_users = root_messages
            .iter()
            .filter(|message| message.role == "user")
            .cloned()
            .collect::<Vec<_>>();
        let worker_messages = store.snapshot(&worker).await.unwrap().messages;
        let worker_state = store.snapshot(&worker).await.unwrap().agent.state;
        let worker_user = worker_messages
            .iter()
            .find(|message| message.role == "user")
            .unwrap();
        assert!(
            !root_users
                .iter()
                .any(|message| message.id == worker_user.id),
            "worker transcript is not part of the branch foreground path"
        );
        // The existing fork API accepts every displayed foreground user boundary;
        // the worker-only boundary is intentionally absent and must never be used.
        for (index, message) in root_users.iter().enumerate() {
            client
                .fork_conversation(&format!("membership-probe-{index}"), &branch_id, message.id)
                .await
                .unwrap();
        }

        let mut app = App::new(root.clone());
        for use_slash in [true, false] {
            app.selected_id = worker.clone();
            app.input = if use_slash {
                "/tree".into()
            } else {
                "unsent worker draft".into()
            };
            app.refresh(&client).await.unwrap();
            assert_eq!(app.snapshot.as_ref().unwrap().agent.id, worker);
            if use_slash {
                assert!(!submit_input(&mut app, &client).await.unwrap());
            } else {
                handle_key(
                    KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                    &mut app,
                    &client,
                )
                .await
                .unwrap();
                handle_key(
                    KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                    &mut app,
                    &client,
                )
                .await
                .unwrap();
                assert_eq!(
                    app.drafts.get(&worker).map(String::as_str),
                    Some("unsent worker draft")
                );
            }
            assert!(app.tree_open);
            assert_eq!(app.selected_id, root);
            assert_eq!(app.visible_branch.as_deref(), Some(branch_id.as_str()));
            assert_eq!(app.snapshot.as_ref().unwrap().agent.id, root);
            let (tree, _) = render_to_string(&mut app, 120, 30);
            assert!(tree.contains("root first path"), "{tree:?}");
            assert!(tree.contains("root second path"), "{tree:?}");
            assert!(!tree.contains("retain this worker"), "{tree:?}");
            assert!(!tree.contains(&worker_user.content), "{tree:?}");

            if use_slash {
                // A stale worker snapshot must be refreshed before f can consume a
                // branch's user-message index; the first press only refreshes it.
                app.snapshot.as_mut().unwrap().agent = store.snapshot(&worker).await.unwrap().agent;
                let branches_before = client.conversation(&root).await.unwrap().branches.len();
                handle_key(
                    KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
                    &mut app,
                    &client,
                )
                .await
                .unwrap();
                assert_eq!(
                    app.conversation.as_ref().unwrap().branches.len(),
                    branches_before
                );
                assert_eq!(app.snapshot.as_ref().unwrap().agent.id, root);
                assert!(app.tree_open);
            }
            handle_key(
                KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
                &mut app,
                &client,
            )
            .await
            .unwrap();
            let fork_id = app.selected_id.clone();
            let fork_branch = app.visible_branch.clone().unwrap();
            assert_ne!(fork_id, root);
            assert_eq!(app.input, root_users[0].content);
            assert!(app.history_readonly());
            assert!(store.snapshot(&fork_id).await.unwrap().messages.is_empty());
            assert_eq!(
                serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
                serde_json::to_value(&root_messages).unwrap()
            );
            assert_eq!(
                serde_json::to_value(store.snapshot(&worker).await.unwrap().messages).unwrap(),
                serde_json::to_value(&worker_messages).unwrap()
            );
            assert_eq!(
                store.snapshot(&worker).await.unwrap().agent.state,
                worker_state
            );
            assert_eq!(
                client.conversation(&root).await.unwrap().token.branch_id,
                branch_id
            );
            assert!(
                client
                    .conversation(&root)
                    .await
                    .unwrap()
                    .branches
                    .iter()
                    .any(|b| b.id == fork_branch)
            );
            assert_eq!(
                std::fs::read_to_string(&marker).unwrap(),
                "unchanged workspace"
            );
        }

        let historical = client
            .fork_conversation("historical-worker-branch", &branch_id, root_users[0].id)
            .await
            .unwrap();
        let historical_branch = client
            .snapshot(&historical.agent_id)
            .await
            .unwrap()
            .branch_id
            .unwrap();
        let current = client.conversation(&root).await.unwrap();
        client
            .activate_conversation(
                "activate-historical-worker-branch",
                current.token,
                &historical_branch,
                ActivationMode::Wait,
            )
            .await
            .unwrap();
        assert_eq!(store.progress_conversation_activation().await.unwrap(), 1);
        let active_history = client.conversation(&root).await.unwrap();
        client
            .submit_branch_input(
                "seed-historical-foreground",
                active_history.token.clone(),
                BranchInput::Send {
                    target_id: historical.agent_id.clone(),
                    text: "history foreground user boundary".into(),
                },
            )
            .await
            .unwrap();
        let history_work = store.claim(&historical.agent_id).await.unwrap().unwrap();
        store
            .finish(&history_work, "history foreground answer", false)
            .await
            .unwrap();
        let historical_worker = client
            .submit(
                "historical-tree-worker",
                Command::Spawn {
                    parent_id: historical.agent_id.clone(),
                    name: "historical-tree-worker".into(),
                    prompt: "history worker boundary".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        let history_worker_work = store.claim(&historical_worker).await.unwrap().unwrap();
        store
            .finish(&history_worker_work, "history worker finding", false)
            .await
            .unwrap();
        let history_worker_messages = store.snapshot(&historical_worker).await.unwrap().messages;
        let history_worker_state = store
            .snapshot(&historical_worker)
            .await
            .unwrap()
            .agent
            .state;
        let now_active = client.conversation(&root).await.unwrap();
        client
            .activate_conversation(
                "return-to-original-branch",
                now_active.token,
                &branch_id,
                ActivationMode::Wait,
            )
            .await
            .unwrap();
        assert_eq!(store.progress_conversation_activation().await.unwrap(), 1);

        app.selected_id = historical_worker.clone();
        app.input = "unsent history-worker draft".into();
        app.refresh(&client).await.unwrap();
        assert!(app.history_readonly());
        assert_eq!(
            app.visible_branch.as_deref(),
            Some(historical_branch.as_str())
        );
        assert_eq!(app.snapshot.as_ref().unwrap().agent.id, historical_worker);
        app.open_tree(&client).await.unwrap();
        assert_eq!(app.selected_id, historical.agent_id);
        assert_eq!(app.snapshot.as_ref().unwrap().agent.id, historical.agent_id);
        assert_eq!(
            app.visible_branch.as_deref(),
            Some(historical_branch.as_str())
        );
        let history_user = app
            .snapshot
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .find(|message| message.role == "user")
            .unwrap()
            .clone();
        let (history_tree, _) = render_to_string(&mut app, 120, 30);
        assert!(history_tree.contains("history foreground user boundary"));
        assert!(!history_tree.contains("history worker boundary"));
        assert_eq!(
            app.drafts.get(&historical_worker).map(String::as_str),
            Some("unsent history-worker draft")
        );
        handle_key(
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        let selected_fork = client
            .conversation(&root)
            .await
            .unwrap()
            .branches
            .into_iter()
            .find(|branch| branch.foreground_id == app.selected_id)
            .unwrap();
        assert_eq!(
            selected_fork.parent_branch_id.as_deref(),
            Some(historical_branch.as_str())
        );
        assert_eq!(selected_fork.fork_message_id, Some(history_user.id));
        assert_eq!(app.input, history_user.content);
        assert_eq!(
            serde_json::to_value(store.snapshot(&historical_worker).await.unwrap().messages)
                .unwrap(),
            serde_json::to_value(history_worker_messages).unwrap()
        );
        assert_eq!(
            store
                .snapshot(&historical_worker)
                .await
                .unwrap()
                .agent
                .state,
            history_worker_state
        );
        assert_eq!(
            client.conversation(&root).await.unwrap().token.branch_id,
            branch_id
        );
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "unchanged workspace"
        );
    }

    #[tokio::test]
    async fn actual_tree_gesture_fork_unsent_activation_lateral_and_stale_input_are_explicit() {
        let store = Store::memory().await.unwrap();
        let client = store.local_client();
        let root = find_or_create_root(&client).await.unwrap();
        for (key, text) in [("one", "original one"), ("two", "original two")] {
            client
                .submit(
                    key,
                    Command::Send {
                        target_id: root.clone(),
                        text: text.into(),
                    },
                )
                .await
                .unwrap();
            let w = store.claim(&root).await.unwrap().unwrap();
            store.finish(&w, "answer", false).await.unwrap();
        }
        let original = serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap();
        let mut app = App::new(root.clone());
        app.refresh(&client).await.unwrap();
        app.input = "unsent original draft".into();
        // Contextual Escape never seeds the double-Escape timer.
        app.input = "/".into();
        app.input_edited();
        handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        assert!(!app.tree_open);
        handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        assert!(app.tree_open);
        let (tree, _) = render_to_string(&mut app, 120, 30);
        assert!(tree.contains("workspace unchanged"));
        assert!(tree.contains("original one"));
        app.input = "unsent original draft".into();
        handle_key(
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        assert!(!app.tree_open);
        assert!(app.history_readonly());
        assert_eq!(app.input, "original two");
        assert_eq!(app.drafts.get(&root).unwrap(), "unsent original draft");
        let fork = app.selected_id.clone();
        let branch = app.visible_branch.clone().unwrap();
        app.input = "EDITED but unsent".into();
        assert!(!submit_input(&mut app, &client).await.unwrap());
        assert_eq!(app.input, "EDITED but unsent");
        assert!(app.status.contains("read-only"));
        assert_eq!(store.snapshot(&fork).await.unwrap().messages.len(), 2);
        app.open_tree(&client).await.unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        assert!(app.activation_dialog);
        handle_key(
            KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        assert_eq!(app.input, "EDITED but unsent");
        assert_eq!(store.progress_conversation_activation().await.unwrap(), 1);
        app.refresh(&client).await.unwrap();
        assert!(!app.history_readonly());
        assert!(!app.conversation_active);
        assert_eq!(app.conversation.as_ref().unwrap().token.branch_id, branch);
        assert_eq!(
            store.snapshot(&fork).await.unwrap().messages.len(),
            2,
            "activation never submits editor"
        );
        submit_input(&mut app, &client).await.unwrap();
        assert!(app.input.is_empty());
        assert_eq!(
            store
                .snapshot(&fork)
                .await
                .unwrap()
                .messages
                .last()
                .unwrap()
                .content,
            "EDITED but unsent"
        );
        let w = store.claim(&fork).await.unwrap().unwrap();
        store.finish(&w, "fork answer", false).await.unwrap();
        app.open_tree(&client).await.unwrap();
        handle_key(
            KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        assert_eq!(app.selected_id, root);
        assert!(app.history_readonly());
        assert_eq!(app.input, "unsent original draft");
        let (history, _) = render_to_string(&mut app, 120, 30);
        assert!(history.contains("HISTORY READ-ONLY"));
        handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut app,
            &client,
        )
        .await
        .unwrap();
        assert!(app.history_readonly());
        assert_eq!(
            serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
            original
        );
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
        assert_eq!(
            super::visible_input_suffix("provenance\nHello Tester", 8),
            "o Tester"
        );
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
    async fn retry_opens_guided_choice_without_ledger_id_repair_or_replay() {
        let store = Store::memory().await.unwrap();
        let root = store
            .execute(
                "root",
                StoreCommand::CreateRoot {
                    name: "root".to_owned(),
                },
            )
            .await
            .unwrap();
        let child = store
            .execute(
                "child",
                StoreCommand::Spawn {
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
        assert!(app.input.is_empty());
        assert!(!app.status_error);
        let recovery = app.recovery.as_ref().unwrap();
        assert!(recovery.warning.contains("billing"));
        assert!(
            recovery
                .operations
                .iter()
                .any(|o| o.invocation.state == demi_core::InvocationState::Unknown)
        );
        app.recovery = None;

        app.input = "/help".to_owned();
        assert!(!submit_input(&mut app, &store).await.unwrap());
        assert!(
            app.status
                .contains("/retry — Retry the viewed agent (may duplicate provider cost)")
        );
    }

    #[tokio::test]
    async fn native_runtime_opens_paused_and_resume_only_schedules_its_conversation() {
        let store = Store::memory().await.unwrap();
        let owner = store.local_client();
        let root = owner
            .submit(
                "root",
                Command::CreateRoot {
                    name: "Demi".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        let other_root = owner
            .submit(
                "other-root",
                Command::CreateRoot {
                    name: "other".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        for (id, target) in [("root-input", &root), ("other-input", &other_root)] {
            owner
                .submit(
                    id,
                    Command::Send {
                        target_id: target.clone(),
                        text: format!("ready {id}"),
                    },
                )
                .await
                .unwrap();
        }
        let cwd = tempfile::tempdir().unwrap();
        let host = Arc::new(OrdinaryNativeHost::new());
        let policy = store
            .native_policy(
                &root,
                host.tools(),
                demi_workspace::native_tools::OrdinaryNativeHost::execution(cwd.path())
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();
        let runtime = Runtime::start_with_native_policy(
            store.clone(),
            Arc::new(demi_core::ScriptedProvider::new(Duration::from_millis(10))),
            RuntimeConfig::default(),
            policy.clone(),
            host,
        )
        .await
        .unwrap();

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            store.snapshot(&root).await.unwrap().agent.state,
            AgentState::Ready
        );
        assert_eq!(
            store.snapshot(&other_root).await.unwrap().agent.state,
            AgentState::Ready,
            "another root stays paused too"
        );

        let mut app = App::with_native_policy(root.clone(), policy);
        app.input = "/resume".into();
        assert!(!submit_input(&mut app, &store.local_client()).await.unwrap());
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let snapshot = store.snapshot(&root).await.unwrap();
                if snapshot
                    .messages
                    .iter()
                    .any(|message| message.content == "Echo: ready root-input")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("resumed conversation should complete its Ready turn");
        assert_eq!(
            store.snapshot(&other_root).await.unwrap().agent.state,
            AgentState::Ready,
            "resuming one conversation does not schedule another root"
        );
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn direct_command_changes_native_role_only_for_subsequent_turns() {
        let store = Store::memory().await.unwrap();
        let owner = store.local_client();
        let root = owner
            .submit(
                "root",
                Command::CreateRoot {
                    name: "Demi".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        let cwd = tempfile::tempdir().unwrap();
        let host = Arc::new(OrdinaryNativeHost::new());
        let policy = store
            .native_policy(
                &root,
                host.tools(),
                demi_workspace::native_tools::OrdinaryNativeHost::execution(cwd.path())
                    .await
                    .unwrap(),
            )
            .await
            .unwrap();

        owner
            .submit(
                "first-input",
                Command::Send {
                    target_id: root.clone(),
                    text: "emissary turn".into(),
                },
            )
            .await
            .unwrap();
        let (work, authority) = store.claim_authorized(&root).await.unwrap().unwrap();
        let first = store.bind_native_run(&policy, &authority).await.unwrap();
        assert_eq!(first.context().role, NativeRole::Emissary);
        assert!(
            first.tools().iter().all(|tool| {
                !matches!(tool.name.as_str(), "write_file" | "edit_file" | "shell")
            })
        );
        store.finish(&work, "done", false).await.unwrap();

        let mut app = App::with_native_policy(root.clone(), policy.clone());
        app.input = "/direct".into();
        assert!(!submit_input(&mut app, &owner).await.unwrap());
        assert!(app.direct_work);
        assert!(
            !app.conversation_active,
            "mode toggle alone does not resume"
        );
        app.input = "subsequent direct turn".into();
        assert!(!submit_input(&mut app, &owner).await.unwrap());
        assert!(app.conversation_active);
        let (_, authority) = store.claim_authorized(&root).await.unwrap().unwrap();
        let direct = store.bind_native_run(&policy, &authority).await.unwrap();
        assert_eq!(direct.context().role, NativeRole::Worker);
        let tools = direct.tools();
        assert!(tools.iter().any(|tool| tool.name == "write_file"));
        assert!(tools.iter().any(|tool| tool.name == "shell"));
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
        let child = owner
            .submit(
                "fixture-child",
                Command::Spawn {
                    parent_id: root.clone(),
                    name: "fixture worker".into(),
                    prompt: "durable prompt".into(),
                },
            )
            .await
            .unwrap();
        let client = owner.for_root(&root).await.unwrap();
        let mut app = App::new(root.clone());
        app.selected_id = child.agent_id.clone();
        app.refresh(&client).await.unwrap();
        assert_eq!(app.agents.len(), 2);
        assert_eq!(app.selected_id, child.agent_id);
        let initial = app.cursor;
        app.input = "user input targets the viewed agent".into();
        assert!(!submit_input(&mut app, &client).await.unwrap());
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
