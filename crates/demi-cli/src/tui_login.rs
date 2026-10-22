//! Transient host authentication modal. No Store/client API or durable transcript writes.
use super::*;
use demi_provider::codex::auth::{CodexAuth, LOGIN_NEEDED, LoginStatus, LoginTask};

#[derive(Default)]
pub(super) struct LoginUi {
    pub auth: Option<Arc<CodexAuth>>,
    pub open: bool,
    pub task: Option<LoginTask>,
    pub status: Option<LoginStatus>,
    scroll: u16,
    notified: bool,
}
impl LoginUi {
    pub fn start(&mut self) -> Result<()> {
        let auth = self
            .auth
            .as_ref()
            .context("/login requires --provider codex.")?;
        anyhow::ensure!(
            self.task.is_none(),
            "Previous sign-in is still finishing; try /login again shortly."
        );
        self.task = Some(auth.start_login());
        self.status = Some(LoginStatus::Starting);
        self.open = true;
        self.scroll = 0;
        self.notified = false;
        Ok(())
    }
    pub async fn poll(&mut self) -> bool {
        if let Some(task) = &mut self.task {
            if self.open {
                self.status = Some(task.status.borrow_and_update().clone());
            }
            if task.is_finished() {
                if !task.join().await && self.open {
                    self.status = Some(LoginStatus::Failed);
                }
                self.task = None;
            }
        }
        if !self.open && !self.notified && self.auth.as_ref().is_some_and(|a| a.needs_login()) {
            self.notified = true;
            return true;
        }
        false
    }
    pub fn dismiss(&mut self) {
        if let Some(task) = &self.task {
            task.cancel();
        }
        self.open = false;
        // Clear the short-lived device code immediately, including on cancellation.
        self.status = None;
    }
    pub async fn shutdown(&mut self) {
        self.dismiss();
        if let Some(mut task) = self.task.take() {
            task.join().await;
        }
    }
}

pub(super) fn handle_login_key(key: KeyEvent, app: &mut App) -> bool {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return true;
    }
    match key.code {
        KeyCode::Up => app.login.scroll = app.login.scroll.saturating_sub(1),
        KeyCode::Down => app.login.scroll = app.login.scroll.saturating_add(1),
        KeyCode::PageUp => app.login.scroll = app.login.scroll.saturating_sub(TRANSCRIPT_PAGE_SIZE),
        KeyCode::PageDown => {
            app.login.scroll = app.login.scroll.saturating_add(TRANSCRIPT_PAGE_SIZE)
        }
        KeyCode::Home => app.login.scroll = 0,
        _ => {}
    }
    if key.code == KeyCode::Esc || key.code == KeyCode::Enter && app.login.task.is_none() {
        app.login.dismiss();
        app.escape_tracker.reset();
        app.set_status(
            "Sign-in dialog closed. No agent resumed; send input or /resume explicitly.".into(),
        );
    }
    false
}
pub(super) fn render_login(frame: &mut Frame<'_>, app: &App) {
    let mut lines = vec![
        Line::from("ChatGPT subscription sign-in · private, transient UI"),
        Line::from(""),
    ];
    match app.login.status.as_ref() {
        Some(LoginStatus::DeviceCode { verification_uri, user_code }) => {
            lines.extend([Line::from("Open this URL in your browser:"), Line::from(verification_uri.clone()), Line::from(""),
                Line::from(format!("Enter code: {user_code}")), Line::from("Do not share this device code. Waiting for authorization…")]);
        }
        Some(LoginStatus::Success) => lines.push(Line::from("Signed in. Enter/Escape closes; no agent resumed and no draft sent.")),
        Some(LoginStatus::Expired) => lines.push(Line::from("Sign-in expired. Close and use /login to try again.")),
        Some(LoginStatus::Failed) => lines.push(Line::from("Sign-in unavailable. Check connectivity/account access or private cache permissions; close and retry /login.")),
        _ => lines.push(Line::from("Preparing sign-in…")),
    }
    lines.extend([
        Line::from(""),
        Line::from("Escape cancels sign-in only · PgUp/PgDn scroll · Ctrl+C quits · conversation unchanged"),
        Line::from(LOGIN_NEEDED),
    ]);
    frame.render_widget(Clear, frame.area());
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((app.login.scroll, 0))
            .block(Block::default().title(" /login ").borders(Borders::ALL)),
        frame.area(),
    );
}
