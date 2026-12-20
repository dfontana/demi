//! Read-only, exact-recipient telemetry and director-tree activity.

use super::board::safe_inline;
use super::chat_identity::shorten_name;
use super::tree::{lifecycle_name, row_forest};
use super::{App, Focus, InputOwner, Link, workspace_header_label};
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEventKind};
use demi_protocol::agent::{
    AgentRow, ContextUsage, HarnessId, Lifecycle, Role, RunStatus, StopReason, UsageSnapshot,
};
use demi_protocol::ids::{AgentId, Timestamp};
use demi_render::{theme, wrap};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

const UNKNOWN: &str = "—";

#[derive(Clone, Copy)]
pub(super) enum DetailKind {
    Identity,
    Workspace,
    Activity,
}

pub(super) struct ChatDetail {
    kind: DetailKind,
    recipient: AgentId,
    origin: AgentId,
    root: Option<AgentId>,
    area: Rect,
    scroll: usize,
    max_scroll: usize,
}

impl ChatDetail {
    pub(super) fn clear_hits(&mut self) {
        self.area = Rect::default();
    }

    fn step(&mut self, delta: isize) {
        self.scroll = self
            .scroll
            .saturating_add_signed(delta)
            .min(self.max_scroll);
    }
}

pub(super) fn model_label(agent: &AgentRow) -> String {
    let model = agent
        .model
        .as_deref()
        .or_else(|| agent.usage.as_ref().and_then(|u| u.model.as_deref()))
        .map(safe_inline)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| UNKNOWN.to_owned());
    let thinking = agent
        .thinking
        .as_deref()
        .map(safe_inline)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| UNKNOWN.to_owned());
    format!("{model}:{thinking}")
}

pub(super) fn usd(usage: Option<&UsageSnapshot>) -> String {
    usage
        .and_then(|u| u.cost_usd)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map_or_else(|| UNKNOWN.into(), |n| format!("${n:.4}"))
}

fn context(usage: Option<&UsageSnapshot>) -> Option<&ContextUsage> {
    usage
        .and_then(|u| u.context.as_ref())
        .filter(|c| c.window > 0)
}

pub(super) fn context_summary(usage: Option<&UsageSnapshot>) -> String {
    let ctx = context(usage);
    let abbreviated = |n| {
        let label = super::text::compact(n);
        label.replace(".0k", "k").replace(".0m", "m")
    };
    let used = ctx
        .and_then(|c| c.used)
        .map_or_else(|| UNKNOWN.into(), abbreviated);
    let window = ctx.map_or_else(|| UNKNOWN.into(), |c| abbreviated(c.window));
    let percent = ctx
        .and_then(|c| c.percent)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map_or_else(|| UNKNOWN.into(), |n| format!("{n:.0}%"));
    format!("ctx {used}/{window} · {percent}")
}

fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, digit) in digits.bytes().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(char::from(digit));
    }
    text
}

pub(super) fn session_status(agent: &AgentRow) -> String {
    match agent.lifecycle {
        Lifecycle::Running => super::tree::status_label(agent).into(),
        Lifecycle::Starting => "starting".into(),
        Lifecycle::Stopped(StopReason::RateLimited { .. }) => "rate limited".into(),
        _ => agent.lifecycle.as_str().into(),
    }
}

pub(super) fn confirms_work(row: &AgentRow) -> bool {
    match row.lifecycle {
        Lifecycle::Starting => true,
        Lifecycle::Running => matches!(
            row.status,
            RunStatus::Starting | RunStatus::Thinking | RunStatus::Tool | RunStatus::Compacting
        ),
        // Retrying usually represents backoff, not a tool or model operation.
        _ => false,
    }
}

pub(super) struct Activity<'a> {
    pub root: &'a AgentRow,
    pub rows: Vec<(&'a AgentRow, usize)>,
}

impl<'a> Activity<'a> {
    pub(super) fn working(&self) -> impl Iterator<Item = &'a AgentRow> + '_ {
        self.rows
            .iter()
            .map(|(row, _)| *row)
            .filter(|row| confirms_work(row))
    }
}

impl App {
    pub(super) fn telemetry_current(&self) -> bool {
        self.link.state == Link::Up
            && self.link.connected
            && !self.link.lists_due
            && !self.link.snapshot_inflight
    }

    pub(super) fn selected_telemetry(&self) -> Option<&AgentRow> {
        let selected = self.selected.as_ref()?;
        self.agent_telemetry(selected)
    }

    pub(super) fn agent_telemetry(&self, id: &AgentId) -> Option<&AgentRow> {
        let mut rows = self.agents.iter().filter(|row| &row.id == id);
        rows.next().filter(|_| rows.next().is_none())
    }

    /// Only uniquely registered rows on complete parent edges count. Rootless
    /// chats can still inspect their own identity, not an invented tree.
    pub(super) fn activity_scope(&self, anchor: &AgentId) -> Option<Activity<'_>> {
        let forest = row_forest(&self.agents);
        let root = |id: &AgentId| {
            forest
                .lineage(id)
                .map_while(|reg| reg.unique().map(|i| &self.agents[i]))
                .find(|row| row.parent_id.is_none() && row.role == Role::Director)
        };
        let director = root(anchor)?;
        let rows = self
            .chat_rows()
            .into_iter()
            .filter_map(|entry| {
                (root(&entry.row.id)?.id == director.id).then_some((entry.row, entry.level))
            })
            .collect();
        Some(Activity {
            root: director,
            rows,
        })
    }

    // Called by leader dispatch and header/rail clicks. No RPC, no selection change.
    pub(super) fn chat_detail_available(&self) -> bool {
        self.selected_telemetry().is_some()
    }

    pub(super) fn open_identity_usage(&mut self) {
        self.open_recipient_detail(DetailKind::Identity);
    }

    pub(super) fn open_active_tree(&mut self) {
        self.open_recipient_detail(DetailKind::Activity);
    }

    /// Project workspace is a read, not a selection. The caller passes the
    /// exact target inspected in the Desk, never a reconstructed name/tag.
    pub(super) fn open_workspace_identity(&mut self, target: &AgentId) {
        if self.input_owner() != InputOwner::Pane && !self.shell_workspace_from_desk() {
            return;
        }
        let Some(origin) = self.selected.clone() else {
            return;
        };
        let Some(agent) = self
            .agent_telemetry(target)
            .filter(|row| row.role == Role::Worker)
        else {
            return;
        };
        if target != &origin
            && !self.activity_scope(&origin).is_some_and(|scope| {
                agent.parent_id.as_ref() == Some(&scope.root.id)
                    && scope.rows.iter().any(|(row, _)| &row.id == target)
            })
        {
            return;
        }
        self.open_chat_detail(DetailKind::Workspace, origin, target.clone());
    }

    fn shell_workspace_from_desk(&self) -> bool {
        self.input_owner() == InputOwner::Desk
            && self.desk_is_open()
            && !self.desk_topic_entry_active()
    }

    fn open_recipient_detail(&mut self, kind: DetailKind) {
        if self.input_owner() != InputOwner::Pane || !self.chat_detail_available() {
            return;
        }
        if let Some(recipient) = self.selected.clone() {
            self.open_chat_detail(kind, recipient.clone(), recipient);
        }
    }

    fn open_chat_detail(&mut self, kind: DetailKind, origin: AgentId, recipient: AgentId) {
        let root = self
            .activity_scope(&recipient)
            .map(|scope| scope.root.id.clone());
        self.cancel_chat_intent();
        self.project_layout_only();
        self.transcript_drag = None;
        self.chat_header.detail = Some(ChatDetail {
            kind,
            recipient,
            origin,
            root,
            area: Rect::default(),
            scroll: 0,
            max_scroll: 0,
        });
        self.dirty = true;
    }

    fn close_chat_detail(&mut self) {
        if let Some(detail) = self.chat_header.detail.take() {
            if self.focus == Focus::Input && self.selected.as_ref() != Some(&detail.origin) {
                self.focus = Focus::Transcript;
            }
            self.project_layout_only();
            self.dirty = true;
        }
    }

    pub(super) fn route_chat_detail_key(&mut self, key: KeyEvent) -> bool {
        let Some(detail) = &mut self.chat_header.detail else {
            return false;
        };
        if key.modifiers.is_empty() {
            let page = detail.area.height.saturating_sub(3).max(1) as isize;
            match key.code {
                KeyCode::Esc => self.close_chat_detail(),
                KeyCode::Up | KeyCode::Char('k') => detail.step(-1),
                KeyCode::Down | KeyCode::Char('j') => detail.step(1),
                KeyCode::PageUp => detail.step(-page),
                KeyCode::PageDown => detail.step(page),
                KeyCode::Home => detail.scroll = 0,
                KeyCode::End => detail.scroll = detail.max_scroll,
                _ => {}
            }
        }
        self.dirty = true;
        true
    }

    pub(super) fn chat_detail_mouse(&mut self, kind: MouseEventKind, at: Position) -> bool {
        let Some(detail) = &mut self.chat_header.detail else {
            return false;
        };
        if detail.area.contains(at) {
            if let Some(delta) = super::mouse::wheel_delta(kind) {
                detail.step(delta);
                self.dirty = true;
            } else if kind == MouseEventKind::Down(MouseButton::Left)
                && at.y == detail.area.bottom().saturating_sub(1)
                && detail.area.height >= 4
                && usize::from(at.x - detail.area.x) < "Esc back".len()
            {
                self.close_chat_detail();
            }
        } else if !detail.area.is_empty() && kind == MouseEventKind::Down(MouseButton::Left) {
            self.close_chat_detail();
        }
        true
    }

    pub(super) fn draw_chat_detail(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let Some(detail) = self.chat_header.detail.as_ref() else {
            return;
        };
        if area.is_empty() {
            // Resize invalidates the previous widget before it can receive a click.
            self.chat_header.detail.as_mut().unwrap().clear_hits();
            return;
        }
        let width = usize::from(area.width);
        let height = usize::from(area.height);
        let (title, lines) = match detail.kind {
            DetailKind::Identity | DetailKind::Workspace => self.identity_page(detail),
            DetailKind::Activity => self.activity_page(detail, width),
        };
        let lines: Vec<_> = lines
            .into_iter()
            .flat_map(|line| wrap::wrap_line(line, width))
            .collect();
        let body = height.saturating_sub(if height >= 4 { 3 } else { 1 });
        let detail = self.chat_header.detail.as_mut().unwrap();
        detail.max_scroll = lines.len().saturating_sub(body);
        detail.scroll = detail.scroll.min(detail.max_scroll);
        detail.area = area;
        let mut page = vec![Line::styled(title, theme::OWNER)];
        if height >= 4 {
            page.push(Line::styled("─".repeat(width), theme::MUTED));
        }
        page.extend(lines.into_iter().skip(detail.scroll).take(body));
        if height >= 4 {
            page.resize(height - 1, Line::default());
            let hint = if detail.max_scroll > 0 {
                "Esc back · ↑/↓ scroll"
            } else {
                "Esc back · view only"
            };
            page.push(Line::styled(hint, theme::MUTED));
        }
        frame.render_widget(Clear, area);
        frame.render_widget(
            Paragraph::new(
                page.into_iter()
                    .map(|line| wrap::truncate(line, width))
                    .collect::<Vec<_>>(),
            ),
            area,
        );
    }

    fn identity_page(&self, detail: &ChatDetail) -> (String, Vec<Line<'static>>) {
        let workspace = matches!(detail.kind, DetailKind::Workspace);
        let id = &detail.recipient;
        let title = if workspace {
            "Workspace · view only"
        } else {
            "Identity & session usage"
        }
        .to_owned();
        if self.selected.as_ref() != Some(&detail.origin) {
            return (
                title,
                vec![Line::styled(
                    "Recipient changed · Esc back",
                    theme::ATTENTION,
                )],
            );
        }
        let Some(agent) = self.agent_telemetry(id) else {
            return (
                title,
                vec![
                    Line::styled("Recipient is no longer available", theme::ATTENTION),
                    Line::raw(safe_inline(&id.0)),
                ],
            );
        };
        if workspace
            && detail.origin != *id
            && (agent.parent_id.as_ref() != detail.root.as_ref()
                || self.activity_scope(id).map(|scope| scope.root.id.clone()) != detail.root)
        {
            return (
                title,
                vec![Line::styled(
                    "Workspace target changed · Esc back",
                    theme::ATTENTION,
                )],
            );
        }
        let current = self.telemetry_current();
        let usage = current.then_some(agent.usage.as_ref()).flatten();
        let ctx = context(usage);
        let unknown = || UNKNOWN.to_owned();
        let token =
            |count: fn(&UsageSnapshot) -> u64| usage.map_or_else(unknown, |u| grouped(count(u)));
        let available = ctx.and_then(|c| c.used.map(|n| c.window.saturating_sub(n)));
        let unknown_context = || UNKNOWN.to_owned();
        let field = |label: &str, value: String| {
            Line::from(vec![
                Span::styled(format!("{label:<13} "), theme::MUTED),
                Span::raw(value),
            ])
        };
        let tag = self.chat_header.tags.get(id).unwrap_or(UNKNOWN);
        let mut rows = vec![
            field(
                if workspace { "Agent" } else { "Recipient" },
                format!("{} {tag}", safe_inline(&agent.name)),
            ),
            field("Agent ID", safe_inline(&id.0)),
            field("Model", model_label(agent)),
            field(
                "State",
                if current && matches!(agent.lifecycle, Lifecycle::Running | Lifecycle::Starting) {
                    session_status(agent)
                } else if current {
                    safe_inline(&lifecycle_name(&agent.lifecycle))
                } else {
                    "stale · not confirmed".into()
                },
            ),
            Line::default(),
            field(
                "Context",
                format!(
                    "{} / {}",
                    ctx.and_then(|c| c.used)
                        .map_or_else(unknown_context, grouped),
                    ctx.map_or_else(unknown_context, |c| grouped(c.window))
                ),
            ),
            field("Available", available.map_or_else(unknown, grouped)),
            field("Session USD", usd(usage)),
            field("Input", token(|u| u.input)),
            field("Output", token(|u| u.output)),
            field("Cache read", token(|u| u.cache_read)),
            field("Cache write", token(|u| u.cache_write)),
        ];
        let reported = usage.map_or_else(unknown, |u| observed_time(u.at));
        let harness = match &agent.harness {
            HarnessId::Pi => "Pi".into(),
            HarnessId::Claude => "Claude".into(),
            HarnessId::Acp(name) => safe_inline(name),
        };
        rows.push(Line::styled(
            format!("{harness} · {reported} · session totals only"),
            theme::MUTED,
        ));
        let workspace_start = rows.len();
        rows.push(Line::default());
        rows.push(field(
            "Workspace",
            workspace_header_label(agent).unwrap_or_else(|| {
                if workspace && current {
                    "No managed workspace".into()
                } else {
                    unknown()
                }
            }),
        ));
        if agent.workspace_stale {
            rows.push(Line::styled("Workspace is stale", theme::ATTENTION));
        }
        rows.push(field(
            "Directory",
            safe_inline(&agent.cwd.display().to_string()),
        ));
        if let Some(diff) = agent.diffstat.filter(|_| current) {
            rows.push(field(
                "Workspace diff",
                format!("{} files +{} -{}", diff.files, diff.added, diff.removed),
            ));
        }
        if let Some(base) = &agent.workspace_base {
            rows.push(field("Workspace base", safe_inline(base)));
        }
        if workspace {
            let workspace_rows = rows.split_off(workspace_start);
            // Agent and ID identify this view explicitly before location.
            rows.splice(2.., workspace_rows);
        }
        (title, rows)
    }

    fn activity_page(&self, detail: &ChatDetail, width: usize) -> (String, Vec<Line<'static>>) {
        if self.selected.as_ref() != Some(&detail.recipient) {
            return (
                "Activity".into(),
                vec![Line::styled(
                    "Recipient changed · Esc back",
                    theme::ATTENTION,
                )],
            );
        }
        let Some(scope) = self
            .activity_scope(&detail.recipient)
            .filter(|scope| Some(&scope.root.id) == detail.root.as_ref())
        else {
            return (
                "Activity".into(),
                vec![Line::styled(
                    "No confirmed director tree for this chat",
                    theme::ATTENTION,
                )],
            );
        };
        let current = self.telemetry_current();
        let title = format!(
            "{} / Activity",
            shorten_name(&safe_inline(&scope.root.name), width.saturating_sub(11))
        );
        let workers = scope
            .working()
            .filter(|row| row.id != scope.root.id)
            .count();
        let summary = if current {
            format!("{workers} workers active · this director only")
        } else {
            "Stale · activity not confirmed".into()
        };
        let mut lines = vec![
            Line::styled(
                summary,
                if current {
                    theme::MUTED
                } else {
                    theme::ATTENTION
                },
            ),
            Line::default(),
        ];
        lines.extend(scope.rows.into_iter().map(|(row, level)| {
            let mark = if row.id == detail.recipient {
                "› "
            } else {
                "  "
            };
            let indent = " ".repeat(level.min(width / 10) * 2);
            let status = if current {
                session_status(row)
            } else {
                UNKNOWN.to_owned()
            };
            let label = self.chat_header.tags.label(
                row,
                &self.agents,
                width.saturating_sub(mark.len() + indent.len() + status.len() + 2),
            );
            let pad = width.saturating_sub(
                mark.len()
                    + indent.len()
                    + unicode_width::UnicodeWidthStr::width(label.as_str())
                    + status.len(),
            );
            Line::from(vec![
                Span::styled(format!("{mark}{indent}{label}"), theme::ACCENT),
                Span::raw(" ".repeat(pad)),
                Span::styled(
                    status,
                    if current {
                        super::chat_header::project_status_style(row)
                    } else {
                        Style::default()
                    },
                ),
            ])
        }));
        (title, lines)
    }
}

fn observed_time(at: Timestamp) -> String {
    let minutes = at.0 / 60_000;
    format!("{:02}:{:02} UTC", minutes / 60 % 24, minutes % 60)
}
