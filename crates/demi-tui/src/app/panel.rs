//! A native, owner-opened list in the selected chat pane. Keystrokes,
//! filter and selection are entirely local. Only a typed decision crosses RPC.
#[cfg(test)]
mod tests;
use super::message::{RecoveryOrigin, Severity};
use super::{App, POPUP_ROWS, Work, draw_popup};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use demi_protocol::{ids::AgentId, panel::*};
use demi_render::theme;
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::{Line, Span},
};
use std::time::{Duration, Instant};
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
    invocation: String,
    editor_rev: u64,
    preparing: Option<Choice>,
    refresh_after_apply: bool,
    visible: Option<Shown>,
    rows_hit: Rect,
    view: Option<PanelView>,
    layer: Layer,
    selected: Option<String>,
    query: String,
    next: Option<PanelOp>,
    loading: bool,
    sent_apply: bool,
    effect_possible: bool,
    disconnect: Option<Box<dyn FnOnce() + Send>>,
    due: Instant,
    notice: String,
    blocked: bool,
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
    fn choose(&mut self, gesture: Gesture) {
        if self.preparing.is_some()
            || self.next.is_some()
            || self.effect_possible
            || self.refresh_after_apply
            || (self.loading && self.sent_apply)
        {
            return;
        }
        let Some(v) = &self.view else {
            return;
        };
        let Some(a) = self
            .action_for(gesture)
            .filter(|a| a.disabled_reason.is_none())
        else {
            return;
        };
        if !self.shown(gesture, &a.action_ref) {
            return;
        }
        let choice = Choice {
            row: self.selected.clone(),
            instance: v.instance.clone(),
            rev: v.rev,
            action_ref: a.action_ref.clone(),
            gesture,
        };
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

impl App {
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
        if self.command_lane == super::sync::CommandLane::Closed {
            self.notice(Severity::Error, "Host worker unavailable; panel not opened");
            return;
        }
        self.clear_leader();
        self.quit_confirmation = None;
        self.message.close();
        self.transcript_drag = None;
        self.panels.generation = self.panels.generation.wrapping_add(1);
        self.panels.sheet = Some(Sheet {
            id,
            invocation: invocation.into(),
            editor_rev: self.editor_revision,
            preparing: None,
            refresh_after_apply: false,
            visible: None,
            rows_hit: Rect::default(),
            view: None,
            layer: Layer::Filter,
            selected: None,
            query: String::new(),
            next: None,
            loading: false,
            sent_apply: false,
            effect_possible: false,
            disconnect: None,
            due: Instant::now(),
            notice: "Opening native panel…".into(),
            blocked: false,
        });
        self.dirty = true;
    }
    pub(super) fn dismiss_panel(&mut self) {
        if let Some(mut s) = self.panels.sheet.take() {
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
            if self.command_lane != super::sync::CommandLane::Closed
                && let Some(v) = s.view
            {
                self.panels.release = Some(PanelCall {
                    agent_id: s.id,
                    op: PanelOp::Close {
                        instance: v.instance,
                    },
                });
            }
            self.commands_due =
                self.command_lane != super::sync::CommandLane::Closed && self.selected.is_some();
            self.dirty = true;
        }
    }
    pub(super) fn check_panel_target(&mut self) {
        if self.panels.sheet.as_ref().is_some_and(|s| {
            self.selected.as_ref() != Some(&s.id)
                || self.editor_revision != s.editor_rev
                || self.agents.iter().all(|a| {
                    a.id != s.id || !matches!(a.lifecycle, demi_protocol::agent::Lifecycle::Running)
                })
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
        if generation != self.panels.generation {
            return;
        }
        let Some(s) = self.panels.sheet.as_mut() else {
            return;
        };
        if disconnect.is_some() {
            s.disconnect = disconnect;
        }
        s.loading = false;
        s.due = Instant::now() + Duration::from_secs(1);
        match result {
            Ok(PanelReply::View { view }) => {
                if s.view.is_none() {
                    s.notice.clear();
                }
                if let Some(j) = &view.job {
                    s.effect_possible = !j.phase.terminal() || j.phase == PanelPhase::Unknown;
                }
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
                        PanelRefusal::Unavailable => "Panel unavailable; attach with space o a",
                        PanelRefusal::Invalid => "Invalid panel",
                        PanelRefusal::Unsupported => "Unsupported panel",
                    }
                );
                s.layer = Layer::List;
                s.next = None;
                s.blocked = true;
            }
            _ => {
                s.effect_possible |= s.sent_apply;
                s.notice = if s.effect_possible {
                    "Outcome unknown; close and inspect before another decision"
                } else {
                    "Panel unavailable; close and reopen or attach"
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
                s.choose(Gesture::Key(c))
            }
            KeyCode::Char('r') => s.issue(PanelOp::Read { instance }),
            KeyCode::Char('c') => {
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
                s.choose(Gesture::Space)
            }
            _ => {}
        };
        true
    }
    pub(super) fn draw_panel(&mut self, f: &mut Frame<'_>, input: Rect, transcript_top: u16) {
        use unicode_segmentation::UnicodeSegmentation;

        let Some(s) = self.panels.sheet.as_mut() else {
            return;
        };
        s.visible = None;
        s.rows_hit = Rect::default();
        let mut rows_start = 0;
        let mut rows_height = 0;
        let width = usize::from(input.width.saturating_sub(2));
        let height = usize::from(input.y.saturating_sub(transcript_top).saturating_sub(2));
        if width == 0 || height == 0 {
            return;
        }

        let editing = matches!(s.layer, Layer::Filter);
        let mut title = format!(
            " {} ",
            s.view.as_ref().map_or(s.invocation.as_str(), |v| &v.title)
        );
        let controls: &[&str] = if s.blocked || s.preparing.is_some() || (s.loading && s.sent_apply)
        {
            &["esc close"]
        } else if editing {
            &["↓/Enter browse", "type to filter"]
        } else {
            &["↑/↓ choose", "/ filter", "r refresh", "esc close"]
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
            let status = if !s.notice.is_empty() {
                Some(Line::styled(
                    s.notice.clone(),
                    if s.blocked {
                        theme::ATTENTION
                    } else {
                        theme::MUTED
                    },
                ))
            } else {
                v.job.as_ref().map(|j| {
                    Line::styled(
                        format!(
                            "{:?}{}",
                            j.phase,
                            if j.can_cancel {
                                " · c Cancel operation"
                            } else {
                                ""
                            }
                        ),
                        match j.phase {
                            PanelPhase::Succeeded => theme::OK,
                            PanelPhase::Failed => theme::ERROR,
                            PanelPhase::Partial
                            | PanelPhase::Unknown
                            | PanelPhase::WaitingForBrowser => theme::ATTENTION,
                            PanelPhase::Pending | PanelPhase::Working => theme::RUNNING,
                            PanelPhase::NoChange | PanelPhase::Cancelled => theme::MUTED,
                        },
                    )
                })
            };
            let slots = height.saturating_sub(lines.len());
            let max_hints = slots
                .saturating_sub(1 + usize::from(status.is_some()))
                .min(3);
            let mut bindings = vec![];
            let hints = if editing || s.blocked {
                vec![]
            } else {
                s.hints(v, width, max_hints, &mut bindings)
            };
            let rows = s.matches();
            let row_slots = slots.saturating_sub(usize::from(status.is_some()) + hints.len());
            // Leave one transcript line above the popup when we can do so
            // without losing the filter, status, action hints or last result.
            let room = (row_slots - usize::from(row_slots > 1)).min(POPUP_ROWS);
            let ix = rows
                .iter()
                .position(|r| Some(&r.id) == s.selected.as_ref())
                .unwrap_or_default();
            if rows.is_empty() && room > 0 {
                lines.push(Line::styled("  No matching rows", theme::MUTED));
            }
            rows_start = lines.len() as u16;
            for r in rows
                .into_iter()
                .skip((ix + 1).saturating_sub(room))
                .take(room)
            {
                let mut line = Line::from(Span::styled(format!(" {} ", r.label), theme::ACCENT));
                for text in [r.state.as_ref(), r.group.as_ref()].into_iter().flatten() {
                    line.push_span(Span::styled(format!("· {text} "), theme::MUTED));
                }
                if Some(&r.id) == s.selected.as_ref() {
                    line = line.style(theme::HIGHLIGHT);
                }
                lines.push(line);
                rows_height += 1;
            }
            if let Some(status) = status
                && lines.len() < height
            {
                lines.push(status);
            }
            lines.extend(hints);
            if room > 0 && width > 2 && !editing {
                s.visible = Some(Shown {
                    rev: v.rev,
                    row: s.selected.clone(),
                    bindings,
                });
            }
        } else if lines.len() < height {
            lines.push(Line::styled(s.notice.clone(), theme::MUTED));
        }

        if let Some((area, _)) = draw_popup(f, input, transcript_top, &title, (0, lines)) {
            s.rows_hit = Rect::new(
                area.x + 1,
                area.y + 1 + rows_start,
                width as u16,
                rows_height,
            );
            if let Some(col) = cursor_column {
                f.set_cursor_position((area.x + 1 + col, area.y + 1));
            }
        }
    }
}
