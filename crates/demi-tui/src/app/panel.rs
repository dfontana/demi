//! Native owner-opened lists. The same sheet drives live panels and the
//! local project MCP draft. Only live producer decisions cross panel RPC.
mod project;
#[cfg(test)]
mod tests;
use super::message::{RecoveryOrigin, Severity};
use super::{App, Focus, POPUP_ROWS, Work};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use demi_protocol::{
    agent::{HarnessId, Lifecycle},
    ids::AgentId,
    panel::*,
};
use demi_render::theme;
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct Panels {
    generation: u64,
    sheet: Option<Sheet>,
    release: Option<PanelCall>,
}
impl Panels {
    #[cfg(test)]
    fn possible(&self) -> bool {
        self.sheet.as_ref().is_some_and(Sheet::possible_effect)
    }

    pub(super) fn reset_review(&mut self) {
        if let Some(s) = &mut self.sheet {
            s.visible = None;
            s.rows_hit = Rect::default();
            s.cancel_shown = false;
        }
    }
    pub(super) fn active(&self) -> bool {
        self.sheet.is_some()
    }
}
#[derive(Default)]
enum Layer {
    #[default]
    List,
    Filter,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Gesture {
    Space,
    Key(char),
}
/// Owner gesture captured from a displayed revision, never inferred from labels.
struct Choice {
    row: Option<String>,
    instance: String,
    rev: u32,
    action_ref: String,
    gesture: Gesture,
}
impl Choice {
    fn current(&self, s: &Sheet) -> bool {
        s.shown(self.gesture, &self.action_ref)
            && self.row == s.selected
            && matches!(s.layer, Layer::List)
            && s.view
                .as_ref()
                .is_some_and(|v| v.instance == self.instance && v.rev == self.rev)
            && s.action_for(self.gesture)
                .is_some_and(|a| a.action_ref == self.action_ref && a.disabled_reason.is_none())
    }
}
/// Only bindings actually drawn for this exact row/revision may be chosen.
struct Shown {
    rev: u32,
    row: Option<String>,
    bindings: Vec<(Gesture, String)>,
}
struct Sheet {
    id: AgentId,
    address: super::desk::DraftScope,
    project: Option<project::ProjectSheet>,
    invocation: String,
    /// A slash-opened panel belongs to that draft; the menu opens the
    /// selected writer independently of the contents or revision of its draft.
    editor_rev: Option<u64>,
    menu_open: bool,
    preparing: Option<Choice>,
    refresh_after_apply: bool,
    visible: Option<Shown>,
    rows_hit: Rect,
    cancel_shown: bool,
    view: Option<PanelView>,
    layer: Layer,
    selected: Option<String>,
    query: String,
    next: Option<PanelOp>,
    loading: bool,
    sent_apply: bool,
    sent_cancel: bool,
    effect_possible: bool,
    disconnect: Option<Box<dyn FnOnce() + Send>>,
    due: Instant,
    notice: String,
    blocked: bool,
    attach_fallback: bool,
}
impl Sheet {
    fn possible_effect(&self) -> bool {
        self.effect_possible || self.loading && self.sent_apply
    }

    fn deciding(&self) -> bool {
        self.preparing.is_some()
            || matches!(self.next, Some(PanelOp::Apply { .. }))
            || (self.loading && self.sent_apply)
    }

    fn matches(&self) -> Vec<&PanelRow> {
        let q = self.query.to_lowercase();
        self.view
            .iter()
            .flat_map(|v| &v.rows)
            .filter(|r| {
                [Some(&r.label), r.group.as_ref(), r.state.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|s| s.to_lowercase().contains(&q))
            })
            .collect()
    }
    fn select(&mut self, delta: isize) {
        let rows = self.matches();
        let index = rows
            .iter()
            .position(|r| Some(&r.id) == self.selected.as_ref())
            .unwrap_or_default();
        self.selected = rows
            .get(
                index
                    .saturating_add_signed(delta)
                    .min(rows.len().saturating_sub(1)),
            )
            .map(|r| r.id.clone());
    }
    fn row(&self) -> Option<&PanelRow> {
        self.view
            .as_ref()?
            .rows
            .iter()
            .find(|r| Some(&r.id) == self.selected.as_ref())
    }
    fn action_for(&self, gesture: Gesture) -> Option<&PanelAction> {
        let panel = self
            .view
            .iter()
            .flat_map(|v| &v.actions)
            .filter(|_| gesture != Gesture::Space);
        let mut matches = self
            .row()
            .into_iter()
            .flat_map(|r| &r.actions)
            .chain(panel)
            .filter(|a| match gesture {
                Gesture::Space => a.direct,
                Gesture::Key(key) => a.key.as_deref().is_some_and(|k| {
                    k.len() == 1
                        && k.as_bytes()[0].is_ascii_uppercase()
                        && char::from(k.as_bytes()[0]) == key
                }),
            });
        let a = matches.next()?;
        matches.next().is_none().then_some(a)
    }
    /// Keep captions whole. Only enabled bindings that fit are remembered.
    fn hints(
        &self,
        v: &PanelView,
        width: usize,
        limit: usize,
        row_reviewed: bool,
        bindings: &mut Vec<(Gesture, String)>,
    ) -> Vec<Line<'static>> {
        let mut lines = vec![];
        let actions = || {
            self.row()
                .into_iter()
                .flat_map(|r| &r.actions)
                .chain(&v.actions)
        };
        // Informational disabled captions must not displace usable shortcuts.
        for disabled in [false, true] {
            for a in actions().filter(|a| a.disabled_reason.is_some() == disabled) {
                let key = a
                    .key
                    .as_deref()
                    .and_then(|k| k.chars().next())
                    .map(Gesture::Key);
                for gesture in [a.direct.then_some(Gesture::Space), key]
                    .into_iter()
                    .flatten()
                {
                    if gesture == Gesture::Space && !row_reviewed {
                        continue;
                    }
                    if self
                        .action_for(gesture)
                        .is_none_or(|current| current.action_ref != a.action_ref)
                    {
                        continue;
                    }
                    let key = match gesture {
                        Gesture::Space => "Space".to_owned(),
                        Gesture::Key(c) => c.to_string(),
                    };
                    let (key_style, label_style, label) = match &a.disabled_reason {
                        Some(reason) => (
                            theme::MUTED,
                            theme::MUTED,
                            format!(": {} ({reason})", a.label),
                        ),
                        None => (theme::ACCENT, Default::default(), format!(": {}", a.label)),
                    };
                    let caption = Line::from(vec![
                        Span::styled(key, key_style),
                        Span::styled(label, label_style),
                    ]);
                    if add_caption(&mut lines, caption, width, limit) && !disabled {
                        bindings.push((gesture, a.action_ref.clone()));
                    }
                }
            }
        }
        lines
    }
    fn shown(&self, gesture: Gesture, action_ref: &str) -> bool {
        self.visible.as_ref().is_some_and(|v| {
            v.row == self.selected
                && self.view.as_ref().is_some_and(|view| view.rev == v.rev)
                && v.bindings
                    .iter()
                    .any(|(g, r)| *g == gesture && r == action_ref)
        })
    }
    fn choice(&self, gesture: Gesture) -> Option<Choice> {
        if self.preparing.is_some()
            || self.next.is_some()
            || self.effect_possible
            || self.refresh_after_apply
            || (self.loading && self.sent_apply)
        {
            return None;
        }
        let v = self.view.as_ref()?;
        let a = self
            .action_for(gesture)
            .filter(|a| a.disabled_reason.is_none())?;
        self.shown(gesture, &a.action_ref).then(|| Choice {
            row: self.selected.clone(),
            instance: v.instance.clone(),
            rev: v.rev,
            action_ref: a.action_ref.clone(),
            gesture,
        })
    }
    fn prepare(&mut self, choice: Choice) {
        self.issue(PanelOp::Prepare {
            instance: choice.instance.clone(),
            rev: choice.rev,
            action_ref: choice.action_ref.clone(),
        });
        self.preparing = Some(choice);
    }
    fn issue(&mut self, op: PanelOp) {
        if self.next.is_none() {
            self.next = Some(op);
        }
    }
    fn filter(&mut self, text: &str) {
        for c in text
            .chars()
            .filter(|c| !c.is_control() && (c.is_whitespace() || plain(&c.to_string(), 4)))
        {
            if self.query.len() + c.len_utf8() > MAX_LABEL {
                break;
            }
            self.query.push(c);
        }
        self.select(0);
    }
}
fn add_caption(
    lines: &mut Vec<Line<'static>>,
    caption: Line<'static>,
    width: usize,
    limit: usize,
) -> bool {
    if caption.width() > width {
        return false;
    }
    if let Some(last) = lines
        .last_mut()
        .filter(|l| l.width() + 3 + caption.width() <= width)
    {
        last.push_span(Span::styled(" · ", theme::MUTED));
        last.spans.extend(caption.spans);
    } else if lines.len() < limit {
        lines.push(caption);
    } else {
        return false;
    }
    true
}

/// Dock a full-width, borderless view above the composer. The labelled rule
/// is the only chrome; use the measured body rows as the mouse hit map.
fn draw_chat_popup(
    frame: &mut Frame<'_>,
    input: Rect,
    top: u16,
    title: &str,
    mut lines: Vec<Line<'static>>,
) -> Option<Rect> {
    let height = (lines.len() as u16 + 1).min(input.y.saturating_sub(top));
    if height < 2 || input.width == 0 {
        return None;
    }
    let area = Rect::new(input.x, input.y - height, input.width, height);
    let width = usize::from(area.width);
    let mut heading = Line::styled(brief_label(title, width), theme::ACCENT);
    heading.push_span(Span::styled(
        "─".repeat(width.saturating_sub(heading.width())),
        theme::MUTED,
    ));
    lines.insert(0, heading);
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(lines), area);
    Some(area)
}

fn brief_label(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut room = width.saturating_sub(1);
    let mut out = String::new();
    for g in text.graphemes(true) {
        if g.width() > room {
            break;
        }
        out.push_str(g);
        room -= g.width();
    }
    if width > 0 {
        out.push('…');
    }
    out
}

impl App {
    /// Resolve only a native offer for the exact /mcp invocation on the
    /// addressed writer, without interpreting the draft or dispatching a slash
    /// command. The daemon and bridge verify the offered route on this lane.
    pub(super) fn open_mcp_manager(&mut self) {
        if !self.popup_chat_available() {
            self.notice(Severity::Info, "Open a chat to inspect its MCP panel");
            return;
        }
        let Some(row) = self.live_composer_address().and_then(|scope| {
            self.agents
                .iter()
                .find(|row| Some(&row.id) == scope.writer())
        }) else {
            self.notice(Severity::Info, "Select a chat first");
            return;
        };
        let id = row.id.clone();
        let unavailable = if row.harness != HarnessId::Pi {
            Some("Native MCP panels require a Pi writer. No command sent.")
        } else if row.lifecycle != Lifecycle::Running {
            Some("No live headless Pi writer. No command sent.")
        } else if !self.command_worker_open() || !self.link.connected {
            Some("Connection unavailable. No command sent.")
        } else {
            None
        };
        if unavailable.is_none() && self.mutation_pending() {
            self.notice(
                Severity::Warning,
                "Another action is in progress; panel not opened.",
            );
            return;
        }
        self.mount_panel(id, "mcp", true);
        if let Some(notice) = unavailable
            && let Some(s) = &mut self.panels.sheet
        {
            s.next = None;
            s.notice = notice.into();
            s.blocked = true;
        }
    }

    pub(super) fn popup_chat_available(&self) -> bool {
        matches!(self.focus, Focus::Input | Focus::Transcript) && !self.desk_is_open()
    }

    fn begin_chat_popup(&mut self) {
        self.dismiss_panel();
        self.clear_leader();
        self.quit_confirmation = None;
        self.message.close();
        self.transcript_drag = None;
        self.dirty = true;
    }

    pub(super) fn begin_panel(&mut self, id: AgentId, invocation: &str, args: &str) {
        if !args.is_empty() {
            self.notice(
                Severity::Error,
                "Native panels take no slash arguments; nothing sent",
            );
            return;
        }
        if self.mutation_pending() {
            self.notice(
                Severity::Warning,
                "Another action is in progress; panel not opened.",
            );
            return;
        }
        if !self.command_worker_open() {
            self.notice(Severity::Error, "Host worker unavailable; panel not opened");
            return;
        }
        self.mount_panel(id, invocation, false);
    }

    fn mount_panel(&mut self, id: AgentId, invocation: &str, menu_open: bool) {
        let Some(address) = self
            .live_composer_address()
            .filter(|scope| scope.writer() == Some(&id))
        else {
            self.notice(Severity::Warning, "Composer changed; panel not opened");
            return;
        };
        self.mount_native_sheet(id, address, invocation, menu_open);
    }

    fn mount_native_sheet(
        &mut self,
        id: AgentId,
        address: super::desk::DraftScope,
        invocation: &str,
        menu_open: bool,
    ) {
        self.begin_chat_popup();
        self.panels.generation = self.panels.generation.wrapping_add(1);
        self.panels.sheet = Some(Sheet {
            id,
            address,
            project: None,
            invocation: invocation.into(),
            editor_rev: (!menu_open).then_some(self.editor_revision),
            menu_open,
            preparing: None,
            refresh_after_apply: false,
            visible: None,
            rows_hit: Rect::default(),
            cancel_shown: false,
            view: None,
            layer: if menu_open {
                Layer::List
            } else {
                Layer::Filter
            },
            selected: None,
            query: String::new(),
            next: menu_open.then_some(PanelOp::Catalog),
            loading: false,
            sent_apply: false,
            sent_cancel: false,
            effect_possible: false,
            disconnect: None,
            due: Instant::now(),
            notice: "Opening native panel…".into(),
            blocked: false,
            attach_fallback: false,
        });
    }
    pub(super) fn dismiss_panel(&mut self) {
        if let Some(mut s) = self.panels.sheet.take() {
            if s.project.is_some() {
                self.panels.generation = self.panels.generation.wrapping_add(1);
                self.invalidate_desk_paint();
                return;
            }
            if s.loading
                && s.sent_apply
                && let Some(disconnect) = s.disconnect.take()
            {
                disconnect();
            }
            if s.possible_effect() {
                let name = self.agent_name(&s.id);
                // This is the catalogued slash name, never its arguments.
                let panel = if valid_id(&s.invocation) {
                    format!("the /{} panel", s.invocation)
                } else {
                    "the panel".into()
                };
                self.recovery(
                    RecoveryOrigin::Panel(s.id.clone()),
                    Severity::Warning,
                    format!("Panel on {name} closed; outcome unknown"),
                    format!("A decision in {panel} on {name} may have taken effect. Reopen {panel} on {name} to inspect; do not repeat the decision. Demi did not retry."),
                );
            }
            self.panels.generation = self.panels.generation.wrapping_add(1);
            if self.command_worker_open()
                && let Some(v) = s.view
            {
                self.panels.release = Some(PanelCall {
                    agent_id: s.id,
                    op: PanelOp::Close {
                        instance: v.instance,
                    },
                });
            }
            self.request_catalog();
            self.dirty = true;
        }
    }
    pub(super) fn check_panel_target(&mut self) {
        if self.panels.sheet.as_ref().is_some_and(|s| {
            if let Some(project) = &s.project {
                return !project.matches(self);
            }
            self.live_composer_address().as_ref() != Some(&s.address)
                || s.editor_rev.is_some_and(|rev| self.editor_revision != rev)
                || self
                    .agents
                    .iter()
                    .all(|a| a.id != s.id || (!s.blocked && a.lifecycle != Lifecycle::Running))
        }) {
            self.dismiss_panel();
        }
    }
    pub(super) fn panel_work(&mut self) -> Option<Work> {
        if let Some(call) = self.panels.release.take() {
            return Some(Work::Panel {
                generation: self.panels.generation.wrapping_sub(1),
                call,
            });
        }
        if self.project_mcp_panel_active() {
            return self.project_mcp_work();
        }
        let s = self.panels.sheet.as_mut()?;
        if s.loading || s.blocked {
            return None;
        }
        if matches!(
            s.next,
            Some(PanelOp::Prepare { .. } | PanelOp::Apply { .. })
        ) && s.preparing.is_some()
            && !s.preparing.as_ref().is_some_and(|choice| choice.current(s))
        {
            s.next = None;
            s.preparing = None;
            s.notice = "State changed; choose again".into();
        }
        let generation = self.panels.generation;
        let work = if let Some(op) = s.next.take() {
            s.sent_apply = matches!(op, PanelOp::Apply { .. });
            s.sent_cancel = matches!(op, PanelOp::CancelJob { .. });
            if s.sent_apply {
                s.preparing = None;
            }

            Work::Panel {
                generation,
                call: PanelCall {
                    agent_id: s.id.clone(),
                    op,
                },
            }
        } else if let Some(v) = &s.view {
            if s.due > Instant::now() {
                return None;
            }
            s.sent_apply = false;
            Work::Panel {
                generation,
                call: PanelCall {
                    agent_id: s.id.clone(),
                    op: PanelOp::Read {
                        instance: v.instance.clone(),
                    },
                },
            }
        } else if s.menu_open {
            return None;
        } else {
            Work::OpenPanel {
                generation,
                id: s.id.clone(),
                invocation: s.invocation.clone(),
            }
        };
        s.loading = true;
        Some(work)
    }
    pub(super) fn panel_worker_closed(&mut self) {
        self.panels.release = None;
        if self.project_mcp_panel_active() {
            self.dismiss_panel();
            return;
        }
        let generation = self.panels.generation;
        if self
            .panels
            .sheet
            .as_ref()
            .is_some_and(|sheet| sheet.loading || sheet.effect_possible)
        {
            // Only an admitted Apply or evidence from an earlier job can
            // make the result uncertain; an unsent plan cannot.
            self.panel_reply(generation, None, Err("Host worker stopped".into()));
        } else {
            self.panel_not_dispatched(generation);
        }
    }

    pub(super) fn panel_not_dispatched(&mut self, generation: u64) {
        if generation == self.panels.generation
            && let Some(s) = self.panels.sheet.as_mut()
        {
            // panel_work staged this dispatch, but it never reached the host.
            // Don't invent a possible Apply effect from an unsent request.
            s.loading = false;
            s.sent_apply = false;
            s.sent_cancel = false;
            s.next = None;
            s.preparing = None;
            s.blocked = true;
            s.notice = "Panel request not attempted: host worker unavailable; Esc to close".into();
            self.dirty = true;
        }
    }

    pub(super) fn panel_reply(
        &mut self,
        generation: u64,
        disconnect: Option<Box<dyn FnOnce() + Send>>,
        result: Result<PanelReply, String>,
    ) {
        self.check_panel_target();
        if generation != self.panels.generation || self.project_mcp_panel_active() {
            return;
        }
        let Some(s) = self.panels.sheet.as_mut() else {
            return;
        };
        if disconnect.is_some() {
            s.disconnect = disconnect;
        }
        s.loading = false;
        s.sent_cancel = false;
        s.due = Instant::now() + Duration::from_secs(1);
        match result {
            Ok(PanelReply::Catalog { routes }) if s.menu_open && s.view.is_none() => {
                let mut matches = routes.into_iter().filter(|r| r.invocation == s.invocation);
                if let Some(route) = matches.next().and_then(|r| r.route)
                    && matches.next().is_none()
                {
                    s.issue(PanelOp::Open { route });
                } else {
                    s.notice = "No native /mcp route for this session.".into();
                    s.blocked = true;
                    s.attach_fallback = true;
                }
            }
            Ok(PanelReply::View { view }) => {
                if s.view.is_none() {
                    s.notice.clear();
                }
                if let Some(j) = &view.job {
                    s.effect_possible = !j.phase.terminal() || j.phase == PanelPhase::Unknown;
                }
                s.cancel_shown = false;
                s.refresh_after_apply = false;
                s.view = Some(view);
                s.select(0);
            }
            Ok(PanelReply::Prepared { prepared }) => {
                let Some(choice) = s.preparing.take() else {
                    return;
                };
                if !choice.current(s)
                    || prepared.instance != choice.instance
                    || prepared.rev != choice.rev
                {
                    s.notice = "State changed; choose again".into();
                } else {
                    s.issue(PanelOp::Apply {
                        instance: choice.instance.clone(),
                        plan: prepared.plan,
                    });
                    s.preparing = Some(choice);
                }
            }
            Ok(PanelReply::Job { job }) => {
                s.cancel_shown = false;
                s.refresh_after_apply = true;
                s.effect_possible = !job.phase.terminal() || job.phase == PanelPhase::Unknown;
                if let Some(v) = &mut s.view {
                    v.job = Some(job);
                }
                s.layer = Layer::List;
                s.notice.clear();
                s.due = Instant::now();
            }
            Ok(PanelReply::Refused { reason }) => {
                let attempted = s.preparing.take().is_some() || s.sent_apply;
                s.effect_possible |= s.sent_apply && reason == PanelRefusal::Unknown;
                if attempted
                    && !s.effect_possible
                    && matches!(reason, PanelRefusal::Busy | PanelRefusal::Stale)
                {
                    s.refresh_after_apply = true;
                    s.next = None;
                    s.sent_apply = false;
                    s.layer = Layer::List;
                    s.notice = if reason == PanelRefusal::Busy {
                        "Writer busy · choose again"
                    } else {
                        "State changed · choose again"
                    }
                    .into();
                    s.due = Instant::now();
                    self.dirty = true;
                    return;
                }
                s.notice = format!(
                    "{} · Esc to close; reopen to inspect",
                    match reason {
                        _ if s.effect_possible => "Outcome unknown; do not repeat",
                        PanelRefusal::Stale => "Stale panel or plan",
                        PanelRefusal::Busy => "Writer or panel job busy",
                        PanelRefusal::Unknown => "Panel result unavailable",
                        PanelRefusal::Unavailable if s.menu_open => "Native /mcp route unavailable",
                        PanelRefusal::Unavailable => "Native panel unavailable",
                        PanelRefusal::Invalid => "Invalid panel",
                        PanelRefusal::Unsupported => "Unsupported panel",
                    }
                );
                s.layer = Layer::List;
                s.next = None;
                s.blocked = true;
                s.attach_fallback =
                    s.menu_open && !s.effect_possible && reason == PanelRefusal::Unavailable;
            }
            _ => {
                s.effect_possible |= s.sent_apply;
                s.notice = if s.effect_possible {
                    "Outcome unknown; close and inspect before another decision"
                } else if s.menu_open {
                    "Native /mcp route unavailable"
                } else {
                    "Panel unavailable; close and reopen"
                }
                .into();
                s.layer = Layer::List;
                s.blocked = true;
                s.next = None;
            }
        }
        self.dirty = true;
    }
    pub(super) fn panel_paste(&mut self, text: &str) -> bool {
        let Some(s) = self.panels.sheet.as_mut() else {
            return false;
        };
        if matches!(s.layer, Layer::Filter) {
            s.filter(text);
            self.dirty = true;
        }
        true
    }
    pub(super) fn panel_mouse(&mut self, wheel: Option<isize>, at: Position) -> bool {
        let Some(s) = self.panels.sheet.as_mut() else {
            return false;
        };
        if let Some(delta) = wheel.filter(|_| s.rows_hit.contains(at))
            && !s.deciding()
            && !s.blocked
        {
            s.select(delta.signum());
            s.visible = None;
            self.dirty = true;
        }
        true
    }

    pub(super) fn panel_key(&mut self, key: KeyEvent) -> bool {
        let Some(s) = self.panels.sheet.as_mut() else {
            return false;
        };
        self.dirty = true;
        // Modified control/global keys never leak to the editor, agent, or tree.
        if !KeyModifiers::SHIFT.contains(key.modifiers) {
            return true;
        }
        if s.blocked {
            if key.code == KeyCode::Esc {
                self.dismiss_panel();
            }
            return true;
        }
        if s.deciding() {
            if key.code == KeyCode::Esc {
                self.dismiss_panel();
            }
            return true;
        }
        if matches!(s.layer, Layer::Filter) {
            match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Down => s.layer = Layer::List,
                KeyCode::Char(c) => s.filter(&c.to_string()),
                KeyCode::Backspace => {
                    use unicode_segmentation::UnicodeSegmentation;
                    if let Some((i, _)) = s.query.grapheme_indices(true).next_back() {
                        s.query.truncate(i);
                    }
                    s.select(0);
                }
                _ => {}
            }
            return true;
        }
        let Some(instance) = s.view.as_ref().map(|v| v.instance.clone()) else {
            if key.code == KeyCode::Esc {
                self.dismiss_panel();
            }
            return true;
        };
        match key.code {
            KeyCode::Esc => self.dismiss_panel(),
            KeyCode::Char('/') => s.layer = Layer::Filter,
            KeyCode::Char(c)
                if c.is_ascii_uppercase() && key.kind == crossterm::event::KeyEventKind::Press =>
            {
                self.choose_panel_action(Gesture::Key(c))
            }
            KeyCode::Char('r') => {
                if s.project.is_some() {
                    self.refresh_project_mcp();
                } else {
                    s.issue(PanelOp::Read { instance });
                }
            }
            KeyCode::Char('c') if s.cancel_shown && key.kind == KeyEventKind::Press => {
                if let Some(j) = s
                    .view
                    .as_ref()
                    .and_then(|v| v.job.as_ref())
                    .filter(|j| j.can_cancel && !j.phase.terminal())
                {
                    s.issue(PanelOp::CancelJob {
                        instance,
                        job: j.job.clone(),
                    });
                    s.cancel_shown = false;
                }
            }
            KeyCode::Up | KeyCode::Char('k') | KeyCode::Down | KeyCode::Char('j') => {
                s.select(if matches!(key.code, KeyCode::Up | KeyCode::Char('k')) {
                    -1
                } else {
                    1
                });
            }
            KeyCode::Char(' ')
                if key.modifiers.is_empty()
                    && key.kind == crossterm::event::KeyEventKind::Press =>
            {
                self.choose_panel_action(Gesture::Space)
            }
            _ => {}
        };
        true
    }

    fn choose_panel_action(&mut self, gesture: Gesture) {
        let Some(s) = self.panels.sheet.as_mut() else {
            return;
        };
        let Some(choice) = s.choice(gesture) else {
            return;
        };
        if s.project.is_some() {
            self.choose_project_mcp(choice);
        } else {
            s.prepare(choice);
        }
    }

    pub(super) fn draw_panel(&mut self, f: &mut Frame<'_>, input: Rect, transcript_top: u16) {
        let width = usize::from(input.width);
        let attach_available = self.attach_command_available();
        let target_label = self
            .panels
            .sheet
            .as_ref()
            .filter(|s| {
                s.menu_open
                    || s.invocation == "mcp"
                    || matches!(s.address, super::desk::DraftScope::Topic(..))
            })
            .map(|s| {
                // Reserve title cells for list controls even with long names.
                if s.project.is_some() {
                    "New project".into()
                } else {
                    self.agent_label(&s.id, width.saturating_sub(22).max(4))
                }
            });
        let Some(s) = self.panels.sheet.as_mut() else {
            return;
        };
        s.visible = None;
        s.rows_hit = Rect::default();
        s.cancel_shown = false;
        let mut rows_start = 0;
        let mut rows_height = 0;
        let height = usize::from(input.y.saturating_sub(transcript_top).saturating_sub(1));
        if width == 0 || height == 0 {
            return;
        }

        let editing = matches!(s.layer, Layer::Filter);
        let mut title = if let Some(name) = target_label {
            format!("/{} · {} ", s.invocation, name)
        } else {
            format!(
                "{} ",
                s.view.as_ref().map_or(s.invocation.as_str(), |v| &v.title)
            )
        };
        // The shell footer owns Esc; the header describes only the active
        // sub-control and never repeats the global command footer.
        let controls: &[&str] = if s.blocked || s.deciding() || s.view.is_none() {
            &[]
        } else if editing {
            &["↓/Enter browse", "type to filter"]
        } else {
            &["↑/↓ choose", "/ filter", "r refresh"]
        };
        for control in controls {
            if title.width() + 3 + control.width() <= width {
                title.push_str("· ");
                title.push_str(control);
                title.push(' ');
            }
        }

        let mut lines = Vec::new();
        let mut cursor_column = None;
        if editing || !s.query.is_empty() {
            let prefix = if width > 9 { "Filter: " } else { "/" };
            let mut tail_width = 0;
            let mut start = s.query.len();
            for (at, g) in s.query.grapheme_indices(true).rev() {
                if prefix.width() + tail_width + g.width() >= width {
                    break;
                }
                tail_width += g.width();
                start = at;
            }
            lines.push(Line::from(vec![
                Span::styled(prefix, theme::ACCENT),
                Span::raw(s.query[start..].to_owned()),
            ]));
            if editing {
                cursor_column = Some((prefix.width() + tail_width).min(width - 1) as u16);
            }
        }
        if let Some(v) = &s.view {
            use demi_render::wrap::wrap_line;
            let slots = height.saturating_sub(lines.len());
            let mut cancel_line = None;
            let mut status = if !s.notice.is_empty() {
                wrap_line(
                    Line::styled(
                        s.notice.clone(),
                        if s.blocked {
                            theme::ATTENTION
                        } else {
                            theme::MUTED
                        },
                    ),
                    width,
                )
            } else if let Some(j) = &v.job {
                let (caption, style) = match j.phase {
                    PanelPhase::Pending => ("Operation pending", theme::RUNNING),
                    PanelPhase::Working => ("Operation running", theme::RUNNING),
                    PanelPhase::WaitingForBrowser => ("Waiting for browser", theme::ATTENTION),
                    PanelPhase::Succeeded => ("Operation succeeded", theme::OK),
                    PanelPhase::NoChange => ("No change", theme::MUTED),
                    PanelPhase::Failed => ("Operation failed", theme::ERROR),
                    PanelPhase::Partial => ("Partial change · inspect state", theme::ATTENTION),
                    PanelPhase::Unknown => ("Outcome unknown · do not repeat", theme::ATTENTION),
                    PanelPhase::Cancelled => ("Operation cancelled", theme::MUTED),
                };
                let with_cancel = format!("{caption} · c: Cancel operation");
                let can_cancel = j.can_cancel
                    && !j.phase.terminal()
                    && !editing
                    && !s.blocked
                    && !s.deciding()
                    && !s.sent_cancel
                    && !s.refresh_after_apply
                    && s.next.is_none();
                let inline_cancel = can_cancel && with_cancel.width() <= width;
                let mut status = wrap_line(
                    Line::styled(
                        if inline_cancel {
                            with_cancel
                        } else {
                            caption.into()
                        },
                        style,
                    ),
                    width,
                );
                if inline_cancel {
                    cancel_line = Some(0);
                } else if can_cancel && "c: Cancel operation".width() <= width {
                    cancel_line = Some(status.len());
                    status.push(Line::styled("c: Cancel operation", theme::ACCENT));
                }
                if !j.phase.terminal() && slots > 2 {
                    status.extend(wrap_line(
                        Line::styled("Closing does not cancel the job.", theme::MUTED),
                        width,
                    ));
                }
                status
            } else if s.project.is_some() {
                v.summary
                    .iter()
                    .map(|summary| Line::styled(brief_label(summary, width), theme::MUTED))
                    .collect()
            } else {
                Vec::new()
            };
            if status.is_empty() && s.loading && s.sent_apply {
                status = wrap_line(
                    Line::styled("Waiting for panel reply…", theme::RUNNING),
                    width,
                );
            }
            if s.project.is_some() {
                let limit = if s.notice.is_empty() {
                    usize::from(slots >= 3)
                } else {
                    slots.saturating_sub(1).clamp(1, 2).min(slots)
                };
                status.truncate(limit);
            } else {
                status.truncate(slots);
            }
            let (detail, row_reviewed) = if s.project.is_some() {
                let budget = slots.saturating_sub(status.len() + 1 + usize::from(!editing));
                project::focused_detail(s.row(), width, budget)
            } else {
                (vec![], true)
            };
            let max_hints = slots.saturating_sub(1 + status.len() + detail.len()).min(3);
            let mut bindings = vec![];
            let hints = if editing || s.blocked || s.possible_effect() || s.refresh_after_apply {
                vec![]
            } else {
                s.hints(v, width, max_hints, row_reviewed, &mut bindings)
            };
            let rows = s.matches();
            let row_slots = slots.saturating_sub(status.len() + hints.len() + detail.len());
            // Leave one transcript line above the popup when we can do so
            // without losing the filter, status, action hints or last result.
            let room = (row_slots - usize::from(row_slots > 1)).min(POPUP_ROWS);
            let ix = rows
                .iter()
                .position(|r| Some(&r.id) == s.selected.as_ref())
                .unwrap_or_default();
            if rows.is_empty() && room > 0 {
                if s.project.is_none() || !v.rows.is_empty() {
                    lines.push(Line::styled("No matching rows", theme::MUTED));
                } else if v.summary.is_some() {
                    lines.push(Line::styled("No configured servers", theme::MUTED));
                }
            }
            rows_start = lines.len() as u16;
            for r in rows
                .into_iter()
                .skip((ix + 1).saturating_sub(room))
                .take(room)
            {
                let mut line = Line::default();
                if s.project.is_some() {
                    let prefix = project::row_prefix(r);
                    let room = width.saturating_sub(prefix.width());
                    line.push_span(Span::styled(prefix, theme::MUTED));
                    line.push_span(Span::styled(brief_label(&r.label, room), theme::ACCENT));
                    line.push_span(Span::raw(" "));
                } else {
                    line.push_span(Span::styled(format!("{} ", r.label), theme::ACCENT));
                }
                let inline_state = r.state.as_ref().filter(|_| s.project.is_none());
                for text in [inline_state, r.group.as_ref()].into_iter().flatten() {
                    line.push_span(Span::styled(format!("· {text} "), theme::MUTED));
                }
                if Some(&r.id) == s.selected.as_ref() {
                    line = line.style(theme::HIGHLIGHT);
                }
                lines.push(line);
                rows_height += 1;
            }
            s.cancel_shown = cancel_line.is_some_and(|line| line < status.len());
            lines.extend(detail);
            lines.extend(status);
            lines.extend(hints);
            if room > 0 && width > 2 && !editing {
                s.visible = Some(Shown {
                    rev: v.rev,
                    row: s.selected.clone(),
                    bindings,
                });
            }
        } else if lines.len() < height {
            use demi_render::wrap::wrap_line;
            let attach_review = s.attach_fallback && attach_available;
            let compact = "Unavailable · Esc, Space a a";
            if attach_review && height <= 2 && compact.width() <= width {
                lines.push(Line::styled(compact, theme::ATTENTION));
            } else {
                let notice = if s.attach_fallback && !attach_available {
                    format!("{} Attach isn't available here.", s.notice)
                } else {
                    s.notice.clone()
                };
                lines.extend(wrap_line(Line::styled(notice, theme::MUTED), width));
            }
            if attach_review && height > 2 {
                lines.extend(wrap_line(
                    Line::styled(
                        "Esc back, then Space a a to review Pi attach.",
                        theme::ACCENT,
                    ),
                    width,
                ));
                lines.extend(wrap_line(
                    Line::styled(
                        "Attaching lets Pi take control of this writer.",
                        theme::MUTED,
                    ),
                    width,
                ));
            }
            lines.truncate(height);
        }

        if let Some(area) = draw_chat_popup(f, input, transcript_top, &title, lines) {
            s.rows_hit = Rect::new(area.x, area.y + 1 + rows_start, area.width, rows_height);
            if let Some(col) = cursor_column {
                f.set_cursor_position((area.x + col, area.y + 1));
            }
        }
    }
}
