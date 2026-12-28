//! The daemon indexes finished reports after each project's checkpoint.
//! Only a painted exact excerpt arms an acknowledgment.
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};

use demi_protocol::ids::{AgentId, DeliveryId, Timestamp};
use demi_protocol::project::{LeadRepliesParams, LeadReplyHistoryPage};
use demi_protocol::topics::{
    AckUpdatesParams, ObservedUpdate, ProjectUpdate, ProjectUpdatesParams,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthChar;

use super::{Action, App, Page, Row, RowId};
use crate::app::host::{DeskRead, DeskReadResult, DeskWrite};
use crate::app::{Focus, InputOwner, Link, OperationError, OperationResult};
use crate::worker::Work;

type ExcerptKey = (AgentId, AgentId, DeliveryId);

#[derive(Default)]
pub(super) struct Updates {
    cached: HashMap<AgentId, Result<Vec<ProjectUpdate>, String>>,
    due: BTreeSet<AgentId>,
    excerpt_due: BTreeSet<ExcerptKey>,
    excerpts: HashMap<ExcerptKey, Result<ExcerptContent, String>>,
    rendered_excerpt: Option<ExcerptLayout>,
    detail: Option<OpenReport>,
    advance: Option<Advance>,
    last_ack_press: Option<Instant>,
    last_lead_press: Option<Instant>,
}

#[derive(Clone, PartialEq, Eq)]
struct ExcerptContent {
    text: String,
    truncated: bool,
}

struct OpenReport {
    update: ProjectUpdate,
    acknowledged: bool,
}

struct ExcerptLayout {
    lead: AgentId,
    id: DeliveryId,
    width: usize,
    content_rows: usize,
    lines: Vec<Line<'static>>,
}

// A legacy terminal sends identical bytes for a tap and for a held key.
// A real release immediately re-arms; otherwise require quiet between bursts.
const LEGACY_ACK_QUIET: Duration = Duration::from_secs(1);

struct Advance {
    report: ObservedUpdate,
    settled_at: Timestamp,
}

impl Updates {
    pub(super) fn cancel_advance(&mut self) {
        self.advance = None;
    }
}

fn excerpt_key(update: &ProjectUpdate) -> ExcerptKey {
    (
        update.scope.director_id.clone(),
        update.scope.lead_id.clone(),
        update.latest.clone(),
    )
}

fn visible_excerpt_glyph(line: &Line<'_>) -> bool {
    line.spans
        .iter()
        .flat_map(|span| span.content.chars())
        .any(|ch| {
            // BRAILLE PATTERN BLANK occupies one cell without painting a dot.
            ch != '\u{2800}'
                && !ch.is_whitespace()
                && UnicodeWidthChar::width(ch).is_some_and(|width| width > 0)
        })
}

impl App {
    pub(in crate::app) fn refresh_desk_updates(&mut self, root: &AgentId) {
        self.desk.update.due.insert(root.clone());
    }

    pub(in crate::app) fn refresh_visible_desk_updates(&mut self) {
        if let Some(root) = self.desk_root() {
            self.refresh_desk_updates(&root);
            self.load_director_topics(&root);
        }
        if let Some(lead) = self.active_topic().and_then(|topic| topic.lead.clone()) {
            self.load_desk_topics(&lead);
        }
        self.refresh_active_topic(false);
    }

    fn project_updates<'a>(
        &'a self,
        root: &'a AgentId,
    ) -> Option<impl Iterator<Item = &'a ProjectUpdate>> {
        if self.link.state != Link::Up {
            return None;
        }
        let rows = self.desk.update.cached.get(root)?.as_ref().ok()?;
        Some(rows.iter().filter(move |update| {
            &update.scope.director_id == root
                && self.desk_verified_lead(root, &update.scope.lead_id)
        }))
    }

    pub(in crate::app) fn desk_update_count(&self) -> Option<usize> {
        let root = self.desk_root()?;
        Some(self.project_updates(&root)?.count())
    }

    fn visible_project_updates(&self) -> impl Iterator<Item = &ProjectUpdate> {
        self.desk
            .root
            .as_ref()
            .and_then(|root| self.project_updates(root))
            .into_iter()
            .flatten()
    }

    /// A Desk preview can use an already loaded excerpt only for the same
    /// director, lead and latest delivery. Merely displaying it isn't a receipt.
    pub(super) fn desk_latest_update(&self, lead: &AgentId) -> Option<String> {
        let update = self
            .visible_project_updates()
            .find(|u| &u.scope.lead_id == lead)?;
        let prefix = format!("Report · turn {}", update.turn);
        let text = self.desk.update.excerpts.get(&excerpt_key(update));
        Some(match text.and_then(|r| r.as_ref().ok()) {
            Some(text) => format!("{prefix} · {}", super::preview_line(&text.text)),
            None => prefix,
        })
    }

    pub(super) fn desk_updates_rows(&self) -> Vec<Row> {
        self.visible_project_updates()
            .map(|update| {
                let lead = &update.scope.lead_id;
                let result = self.desk.update.excerpts.get(&excerpt_key(update));
                let excerpt = match result {
                    Some(Ok(text)) => {
                        let line = super::preview_line(&text.text);
                        if line.is_empty() {
                            "No visible excerpt".into()
                        } else {
                            line
                        }
                    }
                    Some(Err(_)) => "Report excerpt unavailable.".into(),
                    None => "Loading report…".into(),
                };
                Row::new(
                    RowId::Report(lead.clone(), update.latest.clone()),
                    self.desk_agent_label(lead, 24),
                    format!("Turn {}", update.turn),
                    excerpt,
                )
            })
            .collect()
    }

    pub(super) fn desk_updates_empty(&self) -> &'static str {
        if self.link.state != Link::Up {
            return "Offline · Reports unavailable.";
        }
        match self
            .desk
            .root
            .as_ref()
            .and_then(|root| self.desk.update.cached.get(root))
        {
            None => "Checking for reports…",
            Some(Err(_)) => "Updates unavailable. Reopen to refresh.",
            Some(Ok(_)) => "No new reports.",
        }
    }

    pub(super) fn desk_update_work(&mut self) -> Option<Work> {
        if let Some(root) = self.desk.update.due.pop_first() {
            return Some(Work::DeskRead(DeskRead::Updates(ProjectUpdatesParams {
                director_id: root,
            })));
        }
        let (root, lead, id) = self.desk.update.excerpt_due.pop_first()?;
        Some(Work::DeskRead(DeskRead::Excerpt {
            params: LeadRepliesParams {
                root_id: root,
                lead_id: lead,
                before: None,
            },
            id,
        }))
    }

    pub(super) fn desk_updates_loaded(
        &mut self,
        root: AgentId,
        result: Result<Vec<ProjectUpdate>, String>,
    ) {
        if self.link.state != Link::Up {
            return;
        }
        let roots = self
            .director_roots()
            .iter()
            .map(|row| row.id.clone())
            .collect::<BTreeSet<_>>();
        if !roots.contains(&root) {
            return;
        }
        // A refresh can discard or replace the loaded source for this detail.
        // Reuse a layout only until its next canonical update refresh.
        self.desk.update.rendered_excerpt = None;
        let result = result.map(|mut rows| {
            rows.retain(|row| {
                row.scope.director_id == root && self.desk_verified_lead(&root, &row.scope.lead_id)
            });
            rows.sort_by(|a, b| {
                b.settled_at
                    .cmp(&a.settled_at)
                    .then_with(|| a.scope.lead_id.cmp(&b.scope.lead_id))
            });
            rows
        });
        if let Ok(rows) = &result {
            let page = self.desk.page().cloned();
            let open_here = self.desk.root.as_ref() == Some(&root);
            let keep = |(director, lead, id): &ExcerptKey| {
                roots.contains(director)
                    && (director != &root
                        || rows
                            .iter()
                            .any(|row| row.scope.lead_id == *lead && row.latest == *id)
                        || (open_here
                            && matches!(page.as_ref(), Some(Page::Report(project, reply)) if lead == project && id == reply)))
            };
            self.desk.update.excerpts.retain(|key, _| keep(key));
            self.desk.update.excerpt_due.retain(keep);
            if open_here && page == Some(Page::Updates) {
                for row in rows {
                    let key = excerpt_key(row);
                    if !self.desk.update.excerpts.contains_key(&key) {
                        self.desk.update.excerpt_due.insert(key);
                    }
                }
            }
        }
        let changed = self.desk.update.cached.get(&root) != Some(&result);
        self.desk.update.cached.insert(root, result);
        if changed {
            self.invalidate_desk_paint();
        }
    }

    pub(super) fn desk_excerpt_loaded(
        &mut self,
        params: LeadRepliesParams,
        id: DeliveryId,
        result: Result<LeadReplyHistoryPage, String>,
    ) {
        if !self.desk_verified_lead(&params.root_id, &params.lead_id) || self.link.state != Link::Up
        {
            return;
        }
        let result = result.and_then(|page| {
            page.replies
                .into_iter()
                .find(|entry| entry.reply.id == id && entry.reply.result.id == params.lead_id)
                .map(|entry| {
                    let reply = entry.reply.result;
                    ExcerptContent {
                        text: reply.text,
                        truncated: reply.truncated,
                    }
                })
                .ok_or_else(|| "Exact report was not returned".into())
        });
        let key = (params.root_id, params.lead_id, id);
        let changed = self.desk.update.excerpts.get(&key) != Some(&result);
        if self
            .desk
            .update
            .rendered_excerpt
            .as_ref()
            .is_some_and(|layout| layout.lead == key.1 && layout.id == key.2)
        {
            self.desk.update.rendered_excerpt = None;
        }
        self.desk.update.excerpts.insert(key, result);
        if changed {
            self.invalidate_desk_paint();
        }
    }

    pub(in crate::app) fn desk_on_updates(&self) -> bool {
        matches!(self.desk.page(), Some(Page::Updates | Page::Report(_, _)))
    }

    pub(in crate::app) fn desk_updates_help(
        &self,
    ) -> Option<(&'static str, &'static [(&'static str, &'static str)])> {
        if !self.desk_is_open() {
            return None;
        }
        match self.desk.page()? {
            Page::Updates => Some((
                "Updates",
                &[
                    ("j k", "Select a report"),
                    ("Enter / s", "Open report excerpt"),
                    ("Esc", "Back"),
                ],
            )),
            Page::Report(lead, id) => {
                const DETAIL_KEYS: &[(&str, &str)] = &[
                    ("a", "Acknowledge if shown"),
                    ("j k", "Scroll excerpt"),
                    ("l", "Open lead; ack if shown"),
                    ("Esc", "Back to Updates"),
                ];
                // Help owns input now; defer to the footer for viewport eligibility.
                let no_body = self
                    .desk
                    .update
                    .rendered_excerpt
                    .as_ref()
                    .is_none_or(|layout| {
                        layout.lead != *lead || layout.id != *id || layout.content_rows == 0
                    });
                Some(("Report excerpt", &DETAIL_KEYS[usize::from(no_body)..]))
            }
            _ => None,
        }
    }

    pub(in crate::app) fn desk_update_keys_active(&self) -> bool {
        self.desk_on_updates() && self.input_owner() == InputOwner::Desk
    }

    fn desk_report_context(&self) -> bool {
        self.visible
            && !self.terminal_blurred
            && self.link.state == Link::Up
            && self.desk_update_keys_active()
    }

    pub(in crate::app) fn interrupt_desk_update_controls(&mut self) {
        if self.desk_on_updates() {
            self.desk.update.cancel_advance();
            self.invalidate_desk_paint();
        }
    }

    pub(in crate::app) fn begin_desk_update_frame(&mut self) {
        // The frame may not draw the Desk at all (e.g. a full-screen modal).
        if self
            .desk
            .press
            .as_ref()
            .is_some_and(|hit| matches!(hit.action, Action::Disclosure { .. }))
            && self.input_owner() != InputOwner::Desk
        {
            self.desk.press = None;
        }
        let report_action =
            |action: &Action| matches!(action, Action::Acknowledge(_) | Action::ReportLead { .. });
        self.desk.hits.retain(|hit| !report_action(&hit.action));
        if !self.desk_report_context() {
            self.desk.update.cancel_advance();
            if self
                .desk
                .press
                .as_ref()
                .is_some_and(|hit| report_action(&hit.action))
            {
                self.desk.press = None;
            }
        }
    }

    pub(super) fn draw_desk_update_footer(
        &mut self,
        frame: &mut Frame<'_>,
        mut area: Rect,
        page: &Page,
        excerpt_painted: bool,
    ) {
        let Page::Report(lead, id) = page else {
            if !self.desk.selection_visible {
                return;
            }
            let label = "Enter open";
            if usize::from(area.width) >= label.len() {
                self.desk_line(frame, area, label, "", false, None);
            }
            return;
        };
        if !self.desk_report_context()
            || !self
                .desk
                .root
                .as_ref()
                .is_some_and(|root| self.desk_verified_lead(root, lead))
        {
            return;
        }
        let report = ObservedUpdate {
            lead_id: lead.clone(),
            delivery_id: id.clone(),
        };
        const GAP: u16 = 2;
        const LEAD: &str = "l Lead";
        const LEAD_ACK: &str = "l Lead & ack";
        const ACK: &str = "a acknowledge";
        const ACK_SHORT: &str = "a ack";
        let width = usize::from(area.width);
        let can_ack = excerpt_painted
            && !self.mutation_pending()
            && self.ackable_desk_excerpt(&report).is_some();
        let ack_label = if width >= ACK.len() + LEAD_ACK.len() + usize::from(GAP) {
            ACK
        } else {
            ACK_SHORT
        };
        let lead_ack = can_ack && width >= ack_label.len() + LEAD_ACK.len() + usize::from(GAP);
        if can_ack && width >= ack_label.len() {
            let at = Rect::new(area.x, area.y, ack_label.len() as u16, 1);
            self.desk_line(
                frame,
                at,
                ack_label,
                "",
                false,
                Some(Action::Acknowledge(report.clone())),
            );
            let used = area.width.min(at.width + GAP);
            area.x += used;
            area.width -= used;
        }
        let lead_label = if lead_ack { LEAD_ACK } else { LEAD };
        if usize::from(area.width) >= lead_label.len() {
            area.width = lead_label.len() as u16;
            self.desk_line(
                frame,
                area,
                lead_label,
                "",
                false,
                Some(Action::ReportLead {
                    report,
                    acknowledge: lead_ack,
                }),
            );
        }
    }

    pub(in crate::app) fn desk_ack_key_released(&mut self, key: KeyEvent) {
        if key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('a') => self.desk.update.last_ack_press = None,
                KeyCode::Char('l') => self.desk.update.last_lead_press = None,
                _ => {}
            }
        }
    }

    pub(super) fn handle_desk_report_key(&mut self, code: KeyCode, now: Instant) {
        if !self.desk_on_updates() {
            return;
        }
        let last = match code {
            KeyCode::Char('a') => &mut self.desk.update.last_ack_press,
            KeyCode::Char('l') => &mut self.desk.update.last_lead_press,
            _ => return,
        };
        // A key held during loading or navigation must not become a new
        // acknowledgment when another eligible excerpt is painted.
        if let Some(previous) = last.replace(now)
            && now.duration_since(previous) < LEGACY_ACK_QUIET
        {
            return;
        }
        if let Some(hit) = self.desk.hits.iter().find(|hit| {
            matches!(
                (&hit.action, code),
                (Action::Acknowledge(_), KeyCode::Char('a'))
                    | (Action::ReportLead { .. }, KeyCode::Char('l'))
            )
        }) {
            self.activate_desk_action(hit.action.clone());
        }
    }

    fn ackable_desk_excerpt(&self, report: &ObservedUpdate) -> Option<&ProjectUpdate> {
        let detail = self.desk.update.detail.as_ref()?;
        if detail.acknowledged {
            return None;
        }
        let opened = &detail.update;
        // Opaque IDs cannot be ordered. Keep an older displayed report
        // eligible only while its original cutoff is unchanged.
        (opened.scope.lead_id == report.lead_id
            && opened.latest == report.delivery_id
            && self.visible_project_updates().any(|current| {
                current.scope == opened.scope
                    && (current.latest == opened.latest || current.checkpoint == opened.checkpoint)
            }))
        .then_some(opened)
    }

    fn desk_report_director(&self, report: &ObservedUpdate) -> Option<AgentId> {
        let root = self.desk.root.as_ref()?;
        (self.desk_report_context()
            && matches!(self.desk.page(), Some(Page::Report(lead, id)) if lead == &report.lead_id && id == &report.delivery_id)
            && self.desk_verified_lead(root, &report.lead_id))
        .then(|| root.clone())
    }

    pub(super) fn acknowledge_desk_report(&mut self, report: ObservedUpdate) {
        let Some(director_id) = self.desk_report_director(&report) else {
            return;
        };
        let Some(update) = self.ackable_desk_excerpt(&report) else {
            return;
        };
        let settled_at = update.settled_at;
        let params = AckUpdatesParams {
            director_id,
            observed: vec![report.clone()],
        };
        if self.queue(Work::DeskWrite(DeskWrite::Acknowledge(params))) {
            self.desk.update.advance = Some(Advance { report, settled_at });
            self.invalidate_desk_paint();
        }
    }

    pub(super) fn desk_open_report_lead(&mut self, report: ObservedUpdate, acknowledge: bool) {
        let Some(director_id) = self.desk_report_director(&report) else {
            return;
        };
        // Keep the painted report ID before navigation clears the Desk.
        let acknowledge = acknowledge && self.ackable_desk_excerpt(&report).is_some();
        self.desk_open_chat(report.lead_id.clone());
        if acknowledge
            && self.selected.as_ref() == Some(&report.lead_id)
            && self.desk.page().is_none()
            && self.focus == Focus::Transcript
            && self.topic_id().is_none()
        {
            self.queue(Work::DeskWrite(DeskWrite::Acknowledge(AckUpdatesParams {
                director_id,
                observed: vec![report],
            })));
        }
    }

    pub(super) fn desk_ack_done(
        &mut self,
        params: AckUpdatesParams,
        result: OperationResult<Vec<ObservedUpdate>>,
    ) {
        let advance = self.desk.update.advance.take();
        self.refresh_desk_updates(&params.director_id);
        match result {
            Ok(receipts)
                if matches!((params.observed.as_slice(), receipts.as_slice()),
                ([report], [receipt]) if report.lead_id == receipt.lead_id) =>
            {
                let report = &params.observed[0];
                if let Some(detail) = &mut self.desk.update.detail
                    && detail.update.scope.director_id == params.director_id
                    && detail.update.scope.lead_id == report.lead_id
                    && detail.update.latest == report.delivery_id
                {
                    // Disarm immediately even if advancement was canceled while
                    // the receipt was in flight. Keep the frozen turn visible.
                    detail.acknowledged = true;
                }
                if let Some(Ok(cached)) = self.desk.update.cached.get_mut(&params.director_id) {
                    // A concurrent client can advance farther. Remove only
                    // our exact report now; refresh the rest from the daemon.
                    cached.retain(|update| {
                        report.lead_id != update.scope.lead_id
                            || report.delivery_id != update.latest
                    });
                }
                if let Some(advance) = advance
                    && &advance.report == report
                    && self.desk_report_director(report).as_ref() == Some(&params.director_id)
                {
                    self.advance_desk_update(advance);
                }
            }
            Ok(_) => self.desk_write_error(
                "Report acknowledgment",
                params.director_id,
                OperationError::Unconfirmed("Incomplete checkpoint receipt".into()),
                "Refresh Updates to check the stored cutoff.",
            ),
            Err(error) => self.desk_write_error(
                "Report acknowledgment",
                params.director_id,
                error,
                "Refresh Updates to check the stored cutoff.",
            ),
        }
        self.invalidate_desk_paint();
    }

    fn advance_desk_update(&mut self, advance: Advance) {
        let row_id = |update: &ProjectUpdate| {
            RowId::Report(update.scope.lead_id.clone(), update.latest.clone())
        };
        let after = self
            .visible_project_updates()
            .find(|update| {
                update.settled_at < advance.settled_at
                    || (update.settled_at == advance.settled_at
                        && update.scope.lead_id > advance.report.lead_id)
            })
            .map(row_id);
        if let Some(RowId::Report(lead, id)) = after {
            // Replace, not push: Esc always returns directly to the list.
            self.load_desk_report(&lead, &id, false);
            self.desk.pages.pop();
            self.desk
                .pages
                .push((Page::Report(lead.clone(), id.clone()), None));
            let index = self.desk.pages.len().saturating_sub(2);
            if let Some((Page::Updates, selection)) = self.desk.pages.get_mut(index) {
                *selection = Some(RowId::Report(lead, id));
            }
            self.desk.reset_render();
        } else {
            self.desk_back();
            let next = self.visible_project_updates().next().map(row_id);
            self.desk.select(next);
        }
    }

    pub(super) fn desk_open_report(&mut self, lead: AgentId, id: DeliveryId) {
        if self.load_desk_report(&lead, &id, true) {
            self.desk_open(Page::Report(lead, id), None, true);
        }
    }

    pub(super) fn desk_report_turn(&self, lead: &AgentId, id: &DeliveryId) -> Option<u32> {
        self.desk.update.detail.as_ref().and_then(|detail| {
            let report = &detail.update;
            (self.desk.root.as_ref() == Some(&report.scope.director_id)
                && &report.scope.lead_id == lead
                && &report.latest == id)
                .then_some(report.turn)
        })
    }

    fn load_desk_report(&mut self, lead: &AgentId, id: &DeliveryId, retry_error: bool) -> bool {
        let Some(opened) = self
            .visible_project_updates()
            .find(|row| &row.scope.lead_id == lead && &row.latest == id)
            .cloned()
        else {
            return false;
        };
        let key = excerpt_key(&opened);
        self.desk.update.detail = Some(OpenReport {
            update: opened,
            acknowledged: false,
        });
        // Only deliberately entering the report again retries an excerpt
        // read. Redraws, automatic refresh and auto-advance leave errors alone.
        if retry_error
            && self
                .desk
                .update
                .excerpts
                .get(&key)
                .is_some_and(Result::is_err)
        {
            self.desk.update.excerpts.remove(&key);
        }
        if !self.desk.update.excerpts.contains_key(&key) {
            self.desk.update.excerpt_due.insert(key);
        }
        true
    }

    pub(super) fn draw_desk_report(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        lead: &AgentId,
        id: &DeliveryId,
    ) -> bool {
        if area.is_empty() {
            return false;
        }
        let excerpt = self.desk.root.as_ref().and_then(|root| {
            self.desk
                .update
                .excerpts
                .get(&(root.clone(), lead.clone(), id.clone()))
        });
        if let Some(Ok(text)) = excerpt {
            let width = usize::from(area.width);
            let needs_layout = self
                .desk
                .update
                .rendered_excerpt
                .as_ref()
                .is_none_or(|layout| {
                    layout.lead != *lead || layout.id != *id || layout.width != width
                });
            if needs_layout {
                let mut lines = demi_render::markdown::render_document(&text.text, width);
                let content_rows = if lines.iter().any(visible_excerpt_glyph) {
                    lines.len()
                } else {
                    lines = demi_render::wrap::wrap_line(
                        Line::styled("No visible excerpt", demi_render::theme::MUTED),
                        width,
                    );
                    0 // Placeholder and truncation note are not report evidence.
                };
                if text.truncated {
                    if !lines.is_empty() {
                        lines.push(Line::default());
                    }
                    lines.extend(demi_render::wrap::wrap_line(
                        Line::styled("[Report excerpt truncated]", demi_render::theme::MUTED),
                        width,
                    ));
                }
                self.desk.update.rendered_excerpt = Some(ExcerptLayout {
                    lead: lead.clone(),
                    id: id.clone(),
                    width,
                    content_rows,
                    lines,
                });
            }
        }
        let (line_count, placeholder) = match excerpt {
            Some(Ok(_)) => (
                self.desk
                    .update
                    .rendered_excerpt
                    .as_ref()
                    .map_or(0, |layout| layout.lines.len()),
                None,
            ),
            Some(Err(_)) => (
                0,
                Some("Report excerpt unavailable. Reopen the report to retry."),
            ),
            None => (0, Some("Loading report…")),
        };
        let height = usize::from(area.height);
        self.desk.scroll = self.desk.scroll.min(line_count.saturating_sub(height));
        let start = self.desk.scroll;
        let visible = if let Some(layout) = self.desk.update.rendered_excerpt.as_ref()
            && matches!(excerpt, Some(Ok(_)))
        {
            layout
                .lines
                .iter()
                .skip(start)
                .take(height)
                .cloned()
                .collect::<Vec<_>>()
        } else if let Some(placeholder) = placeholder {
            demi_render::wrap::wrap_line(Line::raw(placeholder), usize::from(area.width))
                .into_iter()
                .take(height)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let excerpt_painted = matches!(excerpt, Some(Ok(_)))
            && visible.iter().enumerate().any(|(offset, line)| {
                start + offset
                    < self
                        .desk
                        .update
                        .rendered_excerpt
                        .as_ref()
                        .map_or(0, |layout| layout.content_rows)
                    && visible_excerpt_glyph(line)
            });
        frame.render_widget(Paragraph::new(visible), area);
        excerpt_painted
    }

    pub(in crate::app) fn desk_read_done(
        &mut self,
        request: DeskRead,
        result: Result<DeskReadResult, String>,
    ) {
        use DeskRead as Q;
        use DeskReadResult as R;
        match request {
            Q::ProjectCreateStatus(params) => self.project_create_status_done(params, result),
            Q::ProjectLaunchOptions { params, visit } => {
                self.project_launch_options_done(params, visit, result)
            }
            Q::ProjectMcpCatalog {
                params,
                visit,
                generation,
            } => self.project_mcp_reply(params, visit, generation, result),
            Q::HeldRecoveryStatus { params, historical } => self.held_recovery_status_done(
                &params,
                historical,
                result.and_then(|r| match r {
                    R::HeldRecoveryStatus(receipt) => Ok(receipt),
                    _ => Err("Wrong held recovery status response".into()),
                }),
            ),
            Q::Updates(params) => self.desk_updates_loaded(
                params.director_id,
                result.and_then(|r| match r {
                    R::Updates(rows) => Ok(rows),
                    _ => Err("Wrong updates response".into()),
                }),
            ),
            Q::Excerpt { params, id } => self.desk_excerpt_loaded(
                params,
                id,
                result.and_then(|r| match r {
                    R::Excerpt(page) => Ok(page),
                    _ => Err("Wrong report excerpt response".into()),
                }),
            ),
            Q::Topics(scope) => self.desk_topics_loaded(
                scope,
                result.and_then(|r| match r {
                    R::Topics(rows) => Ok(rows),
                    _ => Err("Wrong topics response".into()),
                }),
            ),
            Q::History(params) => self.desk_topic_history_loaded(
                params,
                result.and_then(|r| match r {
                    R::History(page) => Ok(page),
                    _ => Err("Wrong topic history response".into()),
                }),
            ),
            Q::DirectorTopics(params) => self.director_topics_loaded(
                params,
                result.and_then(|r| match r {
                    R::DirectorTopics(page) => Ok(page),
                    _ => Err("Wrong director topics response".into()),
                }),
            ),
            Q::DirectorHistory(params) => self.director_topic_history_loaded(
                params,
                result.and_then(|r| match r {
                    R::History(page) => Ok(page),
                    _ => Err("Wrong director topic history response".into()),
                }),
            ),
        }
    }
}
