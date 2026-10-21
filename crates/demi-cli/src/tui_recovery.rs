use super::*;
use demi_core::recovery::{RecoveryChoice, RecoveryDirectory};

pub(super) struct DirectoryDialog {
    key: String,
    choice: RecoveryChoice,
    token: demi_core::conversation::BranchToken,
    target: String,
    invocation: String,
    generation: i64,
    input: String,
    prepared: Option<RecoveryDirectory>,
    busy: bool,
}
pub(super) type DirectoryResult = (String, bool, Result<RecoveryDirectory>);

async fn accept(
    app: &mut App,
    client: &Client,
    receipt: demi_core::Receipt,
    choice: RecoveryChoice,
) -> Result<()> {
    app.recovery = None;
    app.recovery_directory = None;
    if choice != RecoveryChoice::Stop {
        app.selected_id = receipt.agent_id;
        if let Some(policy) = &app.native_policy {
            policy.activate();
        }
    }
    app.set_status(if choice == RecoveryChoice::Stop { "Stop accepted; tracked workers must join. No rollback or guaranteed old-process containment.".into() } else { "Fresh linked work accepted, NOT completed. Original uncertainty/evidence retained; duplicate effects/billing remain possible. Native authority is ordinary OS-user authority.".into() });
    let refresh = app.refresh(client).await;
    if choice != RecoveryChoice::Stop {
        // Refresh may clear activity when linked recovery advances the branch token.
        // The accepted fresh attempt has activated the session, so report that state.
        app.conversation_active = true;
    }
    refresh
}

pub(super) async fn poll_directory(app: &mut App, client: &Client) -> Result<()> {
    while let Some(joined) = app.recovery_workers.try_join_next() {
        let (key, confirmed, result) = joined?;
        let Some(dialog) = app.recovery_directory.as_mut().filter(|d| d.key == key) else {
            continue;
        };
        dialog.busy = false;
        match result {
            Ok(directory) if !confirmed => {
                dialog.prepared = Some(directory);
            }
            Ok(directory) => {
                let choice = dialog.choice;
                match client.recover_operation_in_directory(&key, directory).await {
                    Ok(receipt) => accept(app, client, receipt, choice).await?,
                    Err(error) => {
                        app.recovery_directory = None;
                        app.set_error(error.to_string());
                    }
                }
            }
            Err(error) => {
                dialog.prepared = None;
                app.set_error(error.to_string());
            }
        }
    }
    Ok(())
}

async fn directory_key(key: KeyEvent, app: &mut App, client: &Client) -> Result<()> {
    let d = app.recovery_directory.as_mut().expect("directory dialog");
    if d.busy {
        return Ok(());
    }
    match key.code {
        KeyCode::Enter => {
            let confirmed = d.prepared.is_some();
            let request = if let Some(p) = &d.prepared {
                p.request.clone()
            } else {
                match client
                    .prepare_recovery_directory(
                        d.token.clone(),
                        &d.target,
                        &d.invocation,
                        d.choice,
                        d.generation,
                        &d.input,
                    )
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        app.set_error(e.to_string());
                        return Ok(());
                    }
                }
            };
            let prior = d.prepared.clone();
            let id = d.key.clone();
            d.busy = true;
            app.recovery_workers.spawn(async move {
                (
                    id,
                    confirmed,
                    demi_workspace::native_tools::OrdinaryNativeHost::recovery_directory(
                        request, prior,
                    )
                    .await,
                )
            });
        }
        KeyCode::Backspace => {
            d.prepared = None;
            d.input.pop();
        }
        KeyCode::Char(c) if !c.is_control() && !key.modifiers.contains(KeyModifiers::CONTROL) => {
            d.prepared = None;
            if d.input.len() + c.len_utf8() <= 1024 {
                d.input.push(c);
            }
        }
        _ => {}
    }
    Ok(())
}
pub(super) async fn handle_recovery_key(
    key: KeyEvent,
    app: &mut App,
    client: &Client,
) -> Result<()> {
    if app.recovery_directory.is_some() {
        return directory_key(key, app, client).await;
    }
    let Some(view) = app.recovery.clone() else {
        return Ok(());
    };
    match key.code {
        KeyCode::Up => {
            app.recovery_selection = app.recovery_selection.saturating_sub(1);
            app.recovery_scroll = 0;
        }
        KeyCode::Down => {
            app.recovery_selection =
                (app.recovery_selection + 1).min(view.operations.len().saturating_sub(1));
            app.recovery_scroll = 0;
        }
        KeyCode::PageDown => app.recovery_scroll = app.recovery_scroll.saturating_add(8),
        KeyCode::PageUp => app.recovery_scroll = app.recovery_scroll.saturating_sub(8),
        KeyCode::Char(c @ ('s' | 'r' | 'i')) => {
            if app.history_readonly() {
                app.set_error(
                    "Historical branch is read-only; activate it explicitly before recovery."
                        .into(),
                );
                return Ok(());
            }
            let Some(conversation) = &app.conversation else {
                return Ok(());
            };
            let choice = match c {
                's' => RecoveryChoice::Stop,
                'r' => RecoveryChoice::Retry,
                _ => RecoveryChoice::Investigate,
            };
            let result = if let Some(operation) = view.operations.get(app.recovery_selection) {
                client
                    .recover_operation(
                        &Uuid::new_v4().to_string(),
                        conversation.token.clone(),
                        &view.agent.id,
                        &operation.invocation.intent.id,
                        choice,
                    )
                    .await
            } else if choice == RecoveryChoice::Stop {
                // A task can fail before any operation intent exists. Whole-task
                // Stop still has a normal branch-fenced path; infer no effects.
                client
                    .stop_recovery_task(
                        &Uuid::new_v4().to_string(),
                        conversation.token.clone(),
                        &view.agent.id,
                        view.agent.generation,
                    )
                    .await
            } else {
                app.set_error("No operation was recorded; no replay is inferred. Stop this task or dismiss and send explicit fresh input.".into());
                return Ok(());
            };
            match result {
                Ok(receipt) => accept(app, client, receipt, choice).await?,
                Err(error) => {
                    if choice != RecoveryChoice::Stop
                        && error.to_string().contains("Managed repository retains")
                        && let Some(operation) = view.operations.get(app.recovery_selection)
                    {
                        app.recovery_directory = Some(DirectoryDialog {
                            key: Uuid::new_v4().to_string(),
                            choice,
                            token: conversation.token.clone(),
                            target: view.agent.id.clone(),
                            invocation: operation.invocation.intent.id.clone(),
                            generation: view.agent.generation,
                            input: String::new(),
                            prepared: None,
                            busy: false,
                        });
                    }
                    app.recovery_scroll = 0;
                    app.set_error(error.to_string());
                }
            }
        }
        _ => {}
    }
    Ok(())
}
pub(super) fn render_recovery(frame: &mut Frame<'_>, app: &App) {
    let Some(view) = &app.recovery else { return };
    if let Some(d) = &app.recovery_directory {
        let text = if d.busy {
            "Preparing directory on a retained joined worker. Escape cancels this choice; no worker is spawned."
        } else if d.prepared.is_some() {
            "CONFIRM explicit execution override: Enter starts NEW linked work here after revalidation. Edit to change; Escape cancels."
        } else {
            "Choose an existing ABSOLUTE directory outside the blocked repository. Enter validates; then confirm. Escape dismisses without work."
        };
        let canonical = d
            .prepared
            .as_ref()
            .map(|p| serde_json::to_string(&p.execution).unwrap_or_default())
            .unwrap_or_default();
        let error = if app.status_error {
            app.status.as_str()
        } else {
            ""
        };
        frame.render_widget(Paragraph::new(format!("Fresh linked {:?} · alternate directory\n{text}\n\nDirectory: {}\nCanonical execution: {canonical}\n\nOld operation, Unknown, lease and missing join proof stay unchanged. This is ordinary OS-user authority, NOT a sandbox: fresh work may deliberately inspect the old repository. Acceptance is NOT completion.\n\n{error}",d.choice,serde_json::to_string(&d.input).unwrap_or_default())).wrap(Wrap{trim:false}).block(Block::default().title("Explicit recovery directory choice / confirmation").borders(Borders::ALL)), frame.area());
        return;
    }
    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(6),
            Constraint::Min(5),
            Constraint::Length(4),
        ])
        .split(frame.area());
    frame.render_widget(Paragraph::new(format!("Paused recovery · {} [{}] · branch {}\n↑↓ select operation · PgUp/PgDn evidence · r NEW linked Retry · s Stop · i Let agent investigate · Esc dismiss\nOpening/reopening never executes provider, tools, or maintenance work.",view.agent.name,state_label(view.agent.state),short_id(&view.branch_id))).wrap(Wrap{trim:false}),areas[0]);
    let mut lines = Vec::new();
    // Long rejection guidance must be inspectable, not clipped behind a fixed
    // warning footer. Page keys scroll both the error and original evidence.
    if app.status_error {
        lines.push(Line::from(format!("Action unavailable: {}", app.status)));
    }
    lines.push(Line::from(view.warning.clone()));
    if let Some(op) = view.operations.get(app.recovery_selection) {
        lines.push(Line::from(format!(
            "Operation {}/{} · {} ({}) · task {}/{} · run {} · {:?}",
            app.recovery_selection + 1,
            view.operations.len(),
            op.invocation.intent.target,
            op.invocation.intent.version,
            op.task_epoch,
            op.task_attempt,
            short_id(&op.invocation.intent.run_id),
            op.invocation.state
        )));
        lines.push(Line::from("Exact selected operation and retained known/unknown evidence (untrusted; not completion):"));
        // JSON serialization escapes terminal controls. Original evidence is never rewritten.
        lines.push(Line::from(serde_json::to_string(op).unwrap_or_else(|_| {
            "Evidence unavailable; originals retained".into()
        })));
    }
    if view.operations.is_empty() {
        lines.push(Line::from("No durable operation is recorded. No execution is inferred; fresh input remains an explicit choice."));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((app.recovery_scroll, 0))
            .block(
                Block::default()
                    .title("Execution history / provenance (latest 100 operations)")
                    .borders(Borders::ALL),
            ),
        areas[1],
    );
    frame.render_widget(
        Paragraph::new("Unknown effects/billing remain; duplicate work is possible.\nNo guaranteed rollback or old-process containment; inspect evidence above.").wrap(Wrap { trim: false }).block(
            Block::default()
                .title("Risk and limits · old uncertainty remains")
                .borders(Borders::ALL),
        ),
        areas[2],
    );
}
