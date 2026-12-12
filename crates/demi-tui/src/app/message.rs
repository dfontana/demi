//! Timed Notices and an explicitly dismissed, session-local Recovery reader.

use super::{App, Worker, board::safe_inline, centered_rect, mouse::wheel_delta, plain_text};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseButton::Left, MouseEventKind};
use demi_protocol::ids::{AgentId, RequestId};
use demi_render::{
    selection::{CopyRow, selected_cells, selected_text},
    theme, wrap,
};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Style, Stylize},
    text::Line,
    widgets::{Block, Clear, Paragraph},
};
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(10);
const PREVIEW_WIDTH: usize = 80;

type Cell = (usize, usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub(super) fn style(self) -> Style {
        match self {
            Self::Info => theme::FOOTER_BADGE,
            Self::Warning => theme::FOOTER_BADGE.fg(Color::Yellow),
            Self::Error => theme::FOOTER_BADGE.fg(Color::Red),
        }
    }

    pub(super) fn prefix(self) -> &'static str {
        match self {
            Self::Info => "",
            Self::Warning => "Warning: ",
            Self::Error => "Error: ",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RecoveryOrigin {
    Send(AgentId),
    Answer(AgentId, RequestId),
    Panel(AgentId),
    Attach(AgentId),
    ModelScope(AgentId),
    Mutation(&'static str, AgentId),
    DirectorCreate(String),
}

impl RecoveryOrigin {
    fn reminder(&self, app: &App, needs_check: bool) -> String {
        let target = |id| safe_inline(&app.agent_name(id));
        let action = match self {
            Self::Send(id) => format!("send to {}", target(id)),
            Self::Answer(id, _) => format!("answer {}’s request", target(id)),
            Self::Panel(id) => format!("panel on {}", target(id)),
            Self::Attach(id) => format!("attach to {}", target(id)),
            Self::ModelScope(id) => format!("model picker for {}", target(id)),
            Self::Mutation(verb, id) => format!("{} {}", safe_inline(verb), target(id)),
            Self::DirectorCreate(name) => format!("create director {}", safe_inline(name)),
        };
        let label = if needs_check { "Check" } else { "Issue" };
        format!("{label}: {action}")
    }
}

struct Recovery {
    origin: RecoveryOrigin,
    needs_check: bool,
    reminder: String,
    summary: String,
    detail: String,
}

struct Notice {
    severity: Severity,
    text: String,
    until: Instant,
}

#[derive(Default)]
pub(super) struct Feedback {
    notice: Option<Notice>,
    preview: Rect,
    overlay: Option<Reader>,
    // New failures append; another receipt for the same target or a reconnect
    // is not evidence about this attempt. Nothing here is written to disk.
    issues: Vec<Recovery>,
}

struct Reader {
    view: ReaderView,
    body: ReaderBody,
}

enum ReaderView {
    Notice(String),
    Issues {
        index: usize,
        dismissed: bool,
        note: Option<String>,
    },
}

#[derive(Default)]
struct ReaderBody {
    area: Rect,
    inner: Rect,
    scroll: usize,
    max_scroll: usize,
    rows: Vec<CopyRow>,
    drag: Option<(Cell, Cell)>,
}

impl Feedback {
    fn replace(&mut self, severity: Severity, text: &str, now: Instant) {
        let text = message_text(text);
        if !text.trim().is_empty() {
            self.notice = Some(Notice {
                severity,
                text,
                until: now + LIFETIME,
            });
            self.preview = Rect::default();
        }
    }

    fn expire(&mut self, now: Instant) -> bool {
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| now >= notice.until)
        {
            self.notice = None;
            self.preview = Rect::default();
            true
        } else {
            false
        }
    }

    pub(super) fn available(&self) -> bool {
        self.notice.is_some()
    }

    pub(super) fn open(&mut self) -> bool {
        let Some(notice) = &self.notice else {
            return false;
        };
        self.preview = Rect::default();
        self.overlay = Some(Reader {
            view: ReaderView::Notice(format!("{}{}", notice.severity.prefix(), notice.text)),
            body: ReaderBody::default(),
        });
        true
    }

    pub(super) fn is_open(&self) -> bool {
        self.overlay.is_some()
    }

    pub(super) fn preview(&self) -> Rect {
        self.preview
    }

    pub(super) fn close(&mut self) {
        self.overlay = None;
    }

    pub(super) fn invalidate_hits(&mut self) {
        self.preview = Rect::default();
        if let Some(reader) = &mut self.overlay {
            reader.body = ReaderBody {
                scroll: reader.body.scroll,
                ..ReaderBody::default()
            };
        }
    }
}

impl App {
    pub(super) fn notice(&mut self, severity: Severity, text: impl Into<String>) {
        self.message.replace(severity, &text.into(), Instant::now());
        self.dirty = true;
    }

    #[cfg(test)]
    pub(super) fn notice_text(&self) -> &str {
        self.message
            .notice
            .as_ref()
            .map_or("", |notice| &notice.text)
    }

    pub(super) fn recovery(
        &mut self,
        origin: RecoveryOrigin,
        severity: Severity,
        summary: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.record_issue(origin, true, severity, summary.into(), detail.into());
    }

    /// Keep a diagnostic available after the banner expires, without
    /// suggesting that a failed lookup or definite refusal changed state.
    pub(super) fn operation_issue(
        &mut self,
        origin: RecoveryOrigin,
        severity: Severity,
        summary: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.record_issue(origin, false, severity, summary.into(), detail.into());
    }

    fn record_issue(
        &mut self,
        origin: RecoveryOrigin,
        needs_check: bool,
        severity: Severity,
        summary: String,
        detail: String,
    ) {
        let reminder = origin.reminder(self, needs_check);
        let banner = if needs_check || detail.is_empty() {
            summary.clone()
        } else {
            format!("{summary}: {detail}")
        };
        self.notice(severity, banner);
        self.message.issues.push(Recovery {
            origin,
            needs_check,
            reminder,
            summary: format!("{}{}", severity.prefix(), message_text(&summary)),
            detail: message_text(&detail),
        });
    }

    pub(super) fn recovery_reminders(
        &self,
    ) -> impl Iterator<Item = (&RecoveryOrigin, String)> + '_ {
        self.message
            .issues
            .iter()
            .map(|issue| (&issue.origin, issue.reminder.clone()))
    }

    pub(super) fn issue_categories(&self) -> impl Iterator<Item = (&RecoveryOrigin, bool)> + '_ {
        self.message
            .issues
            .iter()
            .map(|issue| (&issue.origin, issue.needs_check))
    }

    #[cfg(test)]
    pub(super) fn issue_origins(&self) -> impl Iterator<Item = &RecoveryOrigin> + '_ {
        self.issue_categories().map(|(origin, _)| origin)
    }

    pub(super) fn notice_visible(&self) -> bool {
        self.message.available() && !self.message.is_open()
    }

    pub(super) fn expire_message(&mut self, now: Instant) -> bool {
        self.message.expire(now)
    }

    pub(super) fn open_issues(&mut self) {
        self.transcript_drag = None;
        self.copied_until = None;
        self.message.preview = Rect::default();
        self.message.overlay = Some(Reader {
            view: ReaderView::Issues {
                index: 0,
                dismissed: false,
                note: None,
            },
            body: ReaderBody::default(),
        });
        self.dirty = true;
    }

    pub(super) fn message_key(&mut self, key: KeyEvent, worker: Option<&Worker>) -> bool {
        let Some(mut reader) = self.message.overlay.take() else {
            return false;
        };
        self.dirty = true;
        if !key.modifiers.is_empty() {
            self.message.overlay = Some(reader);
            return true;
        }
        reader.body.drag = None;
        match key.code {
            KeyCode::Esc => return true,
            KeyCode::Down | KeyCode::Char('j') => reader.body.scroll_by(1),
            KeyCode::Up | KeyCode::Char('k') => reader.body.scroll_by(-1),
            KeyCode::PageDown => reader.body.scroll_by(reader.body.page_step()),
            KeyCode::PageUp => reader.body.scroll_by(-reader.body.page_step()),
            _ => {
                if let ReaderView::Issues {
                    index,
                    dismissed,
                    note,
                } = &mut reader.view
                {
                    match (key.code, key.kind) {
                        (KeyCode::Left | KeyCode::Right, _) => {
                            let step = if key.code == KeyCode::Left { -1 } else { 1 };
                            let next = index
                                .saturating_add_signed(step)
                                .min(self.message.issues.len().saturating_sub(1));
                            if next != *index || *dismissed || note.is_some() {
                                *index = next;
                                *dismissed = false;
                                *note = None;
                                reader.body = ReaderBody::default();
                            }
                        }
                        (KeyCode::Char('d'), KeyEventKind::Press)
                            if !*dismissed && !self.message.issues.is_empty() =>
                        {
                            self.message.issues.remove(*index);
                            *index = (*index).min(self.message.issues.len().saturating_sub(1));
                            // Legacy terminals can deliver repeats as fresh presses.
                            // Require explicit navigation before another dismissal.
                            *dismissed = true;
                            *note = Some("Reminder dismissed, not marked resolved.".into());
                            reader.body = ReaderBody::default();
                        }
                        (KeyCode::Char('e'), KeyEventKind::Press)
                            if !self.message.issues.is_empty() =>
                        {
                            *note = self
                                .export_issues(worker)
                                .err()
                                .map(|error| format!("Error: {error}"));
                            reader.body = ReaderBody::default();
                        }
                        _ => {}
                    }
                }
            }
        }
        self.message.overlay = Some(reader);
        true
    }

    pub(super) fn message_mouse(
        &mut self,
        kind: MouseEventKind,
        at: Position,
        now: Instant,
    ) -> bool {
        let hit_preview = self.message.preview.contains(at);
        self.dirty |= self.expire_message(now);
        let Some(mut reader) = self.message.overlay.take() else {
            // A passive preview is chrome, not part of a selectable transcript.
            return hit_preview;
        };
        let overlay = &mut reader.body;
        let mut copy = None;
        match kind {
            MouseEventKind::Down(Left) => {
                if !overlay.area.is_empty() && !overlay.area.contains(at) {
                    self.dirty = true;
                    return true;
                }
                overlay.drag = None;
                if overlay.inner.contains(at) {
                    let cell = overlay.endpoint(at);
                    if overlay
                        .rows
                        .get(cell.0)
                        .is_some_and(|row| row.contains(cell.1))
                    {
                        overlay.drag = Some((cell, cell));
                    }
                }
            }
            MouseEventKind::Drag(Left) | MouseEventKind::Up(Left) => {
                if let Some((anchor, previous)) = overlay.drag.take() {
                    let end = overlay.endpoint(at);
                    if kind == MouseEventKind::Drag(Left) {
                        overlay.drag = Some((anchor, end));
                    } else if end != anchor || previous != anchor {
                        copy = Some(selected_text(&overlay.rows, anchor, end));
                    }
                }
            }
            _ => {
                if let Some(delta) = wheel_delta(kind).filter(|_| overlay.area.contains(at)) {
                    overlay.scroll_by(delta);
                }
            }
        }
        self.message.overlay = Some(reader);
        if let Some(text) = copy {
            self.copy_selection(text, now);
        }
        self.dirty = true;
        true
    }

    pub(super) fn draw_notice(&mut self, frame: &mut Frame<'_>, area: Rect) {
        self.message.preview = Rect::default();
        if area.is_empty() || self.message.is_open() || self.panels.active() {
            return;
        }
        let Some(notice) = &self.message.notice else {
            return;
        };
        let (first, extra) = notice
            .text
            .split_once('\n')
            .map_or_else(|| (notice.text.as_str(), ""), |(first, _)| (first, " …"));
        let preview = wrap::truncate(
            Line::styled(
                format!("{}{first}{extra}", notice.severity.prefix()),
                notice.severity.style(),
            ),
            usize::from(area.width).min(PREVIEW_WIDTH),
        );
        let width = preview.width() as u16;
        let area = Rect::new(area.right().saturating_sub(width), area.y, width, 1);
        self.message.preview = area;
        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new(preview), area);
    }

    pub(super) fn draw_message(&mut self, frame: &mut Frame<'_>, body: Rect) {
        if self.panels.active() {
            return;
        }
        let Some(reader) = &mut self.message.overlay else {
            return;
        };
        self.transcript.frame_images.clear();
        self.transcript.frame_live = None;
        let area = if body.width < 92 || body.height < 6 {
            body
        } else {
            centered_rect(88, 80, body)
        };
        let copied = self.copied_until.is_some();
        match &reader.view {
            ReaderView::Notice(text) => {
                let title = if area.width >= 42 {
                    " Message · drag to copy · esc close "
                } else {
                    " Message · esc close "
                };
                reader.body.draw(frame, area, title, "", text, copied);
            }
            ReaderView::Issues {
                index,
                dismissed,
                note,
            } => {
                let mut text = issue_text(&self.message.issues, *index, note.as_deref());
                if let Some(problem) = self.link.problem.as_deref() {
                    text.push_str("\n\nCurrent connection\n");
                    text.push_str(&message_text(problem));
                }
                let issue_keys = if self.message.issues.is_empty() {
                    " Esc close "
                } else if *dismissed {
                    " ←/→ select · Esc "
                } else if area.width < 32 {
                    " ←/→ d e Esc "
                } else {
                    " ←/→ select · d dismiss · e editor · Esc "
                };
                reader
                    .body
                    .draw(frame, area, " Issue details ", issue_keys, &text, copied);
            }
        }
    }
}

fn message_text(text: &str) -> String {
    // Literal text only; retain newlines but not terminal or bidi controls.
    text.split('\n')
        .map(|line| safe_inline(&plain_text(line.strip_suffix('\r').unwrap_or(line))))
        .collect::<Vec<_>>()
        .join("\n")
}

fn issue_text(issues: &[Recovery], index: usize, note: Option<&str>) -> String {
    let note = note.map_or_else(String::new, |note| format!("{note}\n\n"));
    let Some(issue) = issues.get(index) else {
        return format!("{note}No unresolved reminders. Esc to close.");
    };
    let request = match &issue.origin {
        RecoveryOrigin::Answer(_, request) => format!("\nRequest: {}", safe_inline(&request.0)),
        _ => String::new(),
    };
    format!(
        "{note}{}{request}\n{}\n\nIssue {}/{} · ←/→ select · ↑/↓ scroll\n\n{}",
        issue.reminder,
        issue.summary,
        index + 1,
        issues.len(),
        issue.detail,
    )
}

impl ReaderBody {
    fn endpoint(&self, at: Position) -> Cell {
        super::selection_endpoint(self.inner, self.rows.len(), at.x, at.y)
    }

    fn page_step(&self) -> isize {
        isize::try_from(self.inner.height.saturating_sub(1).max(1)).expect("terminal bounds")
    }

    fn scroll_by(&mut self, step: isize) {
        self.scroll = self.scroll.saturating_add_signed(step).min(self.max_scroll);
        self.drag = None;
    }

    fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        title: &str,
        keys: &str,
        text: &str,
        copied: bool,
    ) {
        let block = if area.width >= 3 && area.height >= 3 {
            Block::bordered().border_style(theme::ACCENT).title(title)
        } else {
            Block::default()
        };
        let block = if area.width >= 3 && area.height >= 3 {
            if copied {
                block.title_bottom(" Copied ".green().bold())
            } else {
                block.title_bottom(keys)
            }
        } else {
            block
        };
        let inner = block.inner(area);
        let rows: Vec<_> = text
            .split('\n')
            .flat_map(|line| {
                wrap::wrap_selectable(Line::raw(line.to_owned()), usize::from(inner.width))
            })
            .collect();
        self.max_scroll = rows.len().saturating_sub(usize::from(inner.height));
        self.scroll = self.scroll.min(self.max_scroll);
        let (lines, rows): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .skip(self.scroll)
            .take(usize::from(inner.height))
            .unzip();
        if self.inner != inner || self.rows != rows {
            self.drag = None;
        }
        self.area = area;
        self.inner = inner;
        self.rows = rows;
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        frame.render_widget(Paragraph::new(lines), inner);
        if let Some((a, b)) = self.drag.filter(|(a, b)| a != b) {
            for (y, columns) in selected_cells(&self.rows, a, b) {
                for x in columns.filter(|x| *x < usize::from(inner.width)) {
                    frame.buffer_mut()[(inner.x + x as u16, inner.y + y as u16)]
                        .set_style(theme::HIGHLIGHT);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::TextClipboard;
    use crossterm::event::KeyModifiers;
    use ratatui::{Terminal, backend::TestBackend};
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default, Clone)]
    struct Clipboard(Rc<RefCell<Vec<String>>>);

    impl TextClipboard for Clipboard {
        fn set_text(&mut self, text: String) -> Result<(), String> {
            self.0.borrow_mut().push(text);
            Ok(())
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.key(key(code));
    }

    fn snapshot(app: &App) -> &str {
        match &app.message.overlay.as_ref().unwrap().view {
            ReaderView::Notice(text) => text,
            _ => panic!("expected Notice snapshot"),
        }
    }

    #[test]
    fn notice_can_be_opened_only_during_the_window_but_reader_survives_expiry_and_replacement() {
        let start = Instant::now();
        let mut app = App::default();
        app.message.replace(Severity::Error, "Old failure", start);
        assert!(!app.expire_message(start + Duration::from_millis(9_999)));
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(snapshot(&app), "Error: Old failure");
        assert!(app.expire_message(start + LIFETIME));
        assert!(!app.notice_visible());
        assert_eq!(snapshot(&app), "Error: Old failure");
        app.message
            .replace(Severity::Warning, "New warning", start + LIFETIME);
        assert_eq!(snapshot(&app), "Error: Old failure");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(snapshot(&app), "Warning: New warning");
        press(&mut app, KeyCode::Esc);
        assert!(app.expire_message(start + Duration::from_secs(30)));
        press(&mut app, KeyCode::Char('m'));
        assert!(!app.message.is_open() && !app.message.available());
    }

    #[test]
    fn uncertain_send_retains_its_reader_and_check_at_exact_notice_expiry() {
        use crate::app::{Focus, OperationError};
        use crate::worker::{Receipt, Work};

        let id = AgentId::from("agent-a");
        let mut app = App {
            agents: vec![
                serde_json::from_value(serde_json::json!({
                    "id": id, "name":"agent-a", "role":"worker", "depth":0,
                    "harness":"pi", "cwd":"/tmp", "lifecycle":{"state":"running"},
                    "status":"idle", "openRequests":0
                }))
                .unwrap(),
            ],
            selected: Some(id.clone()),
            editor_agent: Some(id.clone()),
            focus: Focus::Input,
            ..App::default()
        };
        app.link.connected = true;
        let draft = "private draft";
        app.paste(draft);
        press(&mut app, KeyCode::Enter);
        let Some(Work::Send(submitted)) = app.pending.take() else {
            panic!("Enter did not submit the draft");
        };
        assert_eq!(submitted.id, id);
        assert_eq!(submitted.text, draft);
        press(&mut app, KeyCode::Esc);
        let key = app.register_send(&submitted);
        app.complete_receipt(Receipt::Sent {
            id: submitted.id,
            key,
            result: Err(OperationError::Unconfirmed("receipt lost".into())),
        });
        let deadline = app.message.notice.as_ref().unwrap().until;
        let banner = "Error: Send to agent-a not confirmed";
        let render = |app: &mut App| {
            let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        assert!(render(&mut app).contains(banner));
        press(&mut app, KeyCode::Char('m'));
        assert_eq!(snapshot(&app), banner);
        app.dirty = false;
        app.tick_visual_deadlines(deadline - Duration::from_millis(1));
        assert!(
            app.message.available() && !app.dirty,
            "one millisecond before expiry"
        );
        assert_eq!(snapshot(&app), banner);

        app.tick_visual_deadlines(deadline);
        assert!(
            app.dirty && !app.message.available(),
            "expire at the boundary and repaint"
        );
        assert_eq!(
            snapshot(&app),
            banner,
            "the reader owns an immutable snapshot"
        );
        assert!(render(&mut app).contains(banner));
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.quit && app.quit_confirmation.is_none());
        assert_eq!(snapshot(&app), banner);

        press(&mut app, KeyCode::Esc);
        let restored = render(&mut app);
        assert!(
            !app.message.is_open() && !restored.contains(banner),
            "{restored}"
        );
        assert!(
            restored.contains("Check: send to agent-a") && restored.contains(draft),
            "{restored}"
        );
        press(&mut app, KeyCode::Char('m'));
        assert!(!app.message.is_open(), "an expired Notice cannot reopen");
        press(&mut app, KeyCode::Esc); // reset the editor's ordinary `m` prefix
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('l'));
        let issues = render(&mut app);
        assert!(
            issues.contains("Issue details") && issues.contains("receipt lost"),
            "{issues}"
        );
        assert_eq!(app.editor.text(), draft);
        assert_eq!(app.selected, Some(id));
        assert!(app.pending.is_none() && app.action.is_none() && !app.mutation_pending());
    }

    #[test]
    fn passive_notice_is_right_aligned_with_a_bounded_hit_area() {
        let mut app = App::default();
        let row = Rect::new(2, 3, 116, 1);
        let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
        for text in ["Short".to_owned(), "x".repeat(120)] {
            app.notice(Severity::Info, text);
            terminal.draw(|frame| app.draw_notice(frame, row)).unwrap();
            let preview = app.message.preview;
            assert_eq!(preview.right(), row.right());
            assert_eq!(preview.y, row.y);
            assert!((1..=PREVIEW_WIDTH).contains(&usize::from(preview.width)));
            assert!(!app.message_mouse(
                MouseEventKind::ScrollDown,
                Position::new(row.x, row.y),
                Instant::now()
            ));
        }
    }

    #[test]
    fn issue_details_shows_the_live_connection_reason_without_recording_a_recovery() {
        let mut app = App::default();
        app.lost("Disconnected: fixture link reason; reconnecting…".into());
        app.open_issues();
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        let screen = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
            terminal
                .draw(|frame| app.draw_message(frame, frame.area()))
                .unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        assert!(screen(&mut app, &mut terminal).contains("fixture link reason"));
        assert_eq!(app.issue_origins().count(), 0);
        assert!(!app.notice_visible());
        app.link.problem = None;
        assert!(!screen(&mut app, &mut terminal).contains("fixture link reason"));
        assert!(app.message.is_open());
    }

    #[test]
    fn overlay_copies_graphemes_beyond_banner_expiry_and_resize_cancels_drag() {
        let mut app = App::default();
        let clipboard = Clipboard::default();
        app.clipboard = Box::new(clipboard.clone());
        app.notice(Severity::Info, "one 界\nline two");
        press(&mut app, KeyCode::Char('m'));
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let inner = app.message.overlay.as_ref().unwrap().body.inner;
        app.mouse(MouseEventKind::Down(Left), inner.x, inner.y);
        app.mouse(MouseEventKind::Drag(Left), inner.x + 4, inner.y + 1);
        app.mouse_at(
            MouseEventKind::Up(Left),
            inner.x + 4,
            inner.y + 1,
            Instant::now() + LIFETIME,
        );
        assert_eq!(&*clipboard.0.borrow(), &["one 界\nline "]);
        assert!(app.message.is_open() && !app.message.available());
        app.mouse(MouseEventKind::Down(Left), inner.x, inner.y);
        app.terminal_resized();
        app.mouse(MouseEventKind::Up(Left), inner.x + 4, inner.y + 1);
        assert_eq!(clipboard.0.borrow().len(), 1);
        app.key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key(KeyCode::Char('q'))
        });
        app.paste("never hits the composer");
        assert!(!app.quit && app.quit_confirmation.is_none() && app.editor.text().is_empty());
        press(&mut app, KeyCode::Esc);
        assert!(!app.message.is_open());
    }

    #[test]
    fn distinct_recovery_attempts_survive_other_notices_offline_and_only_dismiss_selected() {
        let mut app = App::default();
        let a = AgentId("agent-a".into());
        let b = AgentId("agent-b".into());
        app.recovery(
            RecoveryOrigin::Send(a.clone()),
            Severity::Error,
            "First send",
            "Check queue",
        );
        app.recovery(
            RecoveryOrigin::Answer(b.clone(), RequestId("request-id".into())),
            Severity::Error,
            "Answer not confirmed",
            "Inspect Inbox",
        );
        app.recovery(
            RecoveryOrigin::Send(a.clone()),
            Severity::Error,
            "Second send",
            "Check transcript",
        );
        app.notice(Severity::Info, "Copied");
        app.expire_message(Instant::now() + Duration::from_secs(30));
        let reminders: Vec<_> = app.recovery_reminders().map(|(_, text)| text).collect();
        assert_eq!(
            reminders,
            [
                "Check: send to agent-a",
                "Check: answer agent-b’s request",
                "Check: send to agent-a"
            ]
        );
        assert!(!app.message.available());
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char('l'));
        assert!(app.message.is_open());
        press(&mut app, KeyCode::Right);
        let text = issue_text(&app.message.issues, 1, None);
        assert!(text.contains("Request: request-id"));
        press(&mut app, KeyCode::Char('y'));
        app.key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key(KeyCode::Char('d'))
        });
        assert_eq!(app.message.issues.len(), 3);
        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.message.issues.len(), 2);
        assert_eq!(app.message.issues[0].summary, "Error: First send");
        assert_eq!(app.message.issues[1].summary, "Error: Second send");
        assert!(!app.mutation_pending() && app.pending.is_none());
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.recovery_reminders().count(), 2);
    }

    #[test]
    fn asynchronous_forms_wait_for_the_visible_reader_to_close() {
        use crate::app::{OperationError, remove::RemoveChoice};
        use crate::worker::Completion;
        let id = AgentId::from("agent-a");
        let reason = "fixture operation refusal";
        let completions = [
            Completion::Removed {
                id: id.clone(),
                choice: RemoveChoice::Keep,
                result: Err(OperationError::Refused(reason.into())),
            },
            Completion::DirectorCreated {
                requested_name: "new root".into(),
                requested_repo_keys: vec!["original repo".into()],
                result: Err(OperationError::Refused(reason.into())),
            },
        ];
        let mut terminal = Terminal::new(TestBackend::new(110, 20)).unwrap();
        let screen = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
            terminal.draw(|frame| app.draw(frame)).unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        for completion in completions {
            let mut app = App::default();
            app.recovery(
                RecoveryOrigin::Send(id.clone()),
                Severity::Error,
                "Send not confirmed",
                "Check the transcript",
            );
            app.open_issues();
            // A pending form's result can arrive after Issue details opens.
            app.complete(completion);
            let text = screen(&mut app, &mut terminal);
            assert!(text.contains("Issue details") && !text.contains(reason));
            app.paste("must not edit a hidden form or the draft");
            app.mouse(MouseEventKind::ScrollDown, 0, 0);
            press(&mut app, KeyCode::Char('d'));
            assert!(app.remove.is_some() || app.director_create.is_some());
            assert!(app.editor.text().is_empty());
            if let Some(dialog) = &app.director_create {
                assert_eq!(dialog.name, "new root");
                assert!(dialog.checked.contains("original repo"));
            }
            assert_eq!(app.issue_origins().count(), 0, "the visible reader owns d");
            press(&mut app, KeyCode::Esc);
            assert!(screen(&mut app, &mut terminal).contains(reason));
        }
    }

    #[test]
    fn issue_text_is_literal_safe_and_scrolls_to_tail_on_narrow_terminals() {
        let mut app = App::default();
        app.recovery(
            RecoveryOrigin::Attach(AgentId("host/名\u{1b}\u{202e}".into())),
            Severity::Warning,
            "Lost \u{1b}[31mcontrol\u{1b}[0m",
            format!("{}\r\nTAIL", "界x".repeat(100)),
        );
        let text = issue_text(&app.message.issues, 0, None);
        assert!(text.contains("host/名\\u{001b}\\u{202e}"));
        assert!(text.contains("Warning: Lost control"));
        assert!(!text.contains(['\u{1b}', '\u{202e}', '\r']));
        app.open_issues();
        for (width, height) in [(0, 0), (1, 2), (18, 5), (28, 8), (40, 12)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| app.draw_message(frame, frame.area()))
                .unwrap();
        }
        let mut terminal = Terminal::new(TestBackend::new(18, 5)).unwrap();
        terminal
            .draw(|frame| app.draw_message(frame, frame.area()))
            .unwrap();
        let reader = app.message.overlay.as_mut().unwrap();
        assert!(reader.body.max_scroll > 15);
        reader.body.scroll_by(isize::MAX);
        terminal
            .draw(|frame| app.draw_message(frame, frame.area()))
            .unwrap();
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .windows(4)
                .any(|row| row.iter().map(|c| c.symbol()).eq(["T", "A", "I", "L"]))
        );
    }
}
