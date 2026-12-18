//! Updates are an independent lane: the daemon indexes changes since its
//! checkpoint, while the UI acknowledges only canonical IDs actually painted.
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};

use demi_protocol::ids::{AgentId, DeliveryId, Timestamp};
use demi_protocol::project::{LeadRepliesParams, LeadReplyHistoryPage};
use demi_protocol::topics::{
    AckUpdatesParams, MAX_UPDATE_ACK_BATCH, ObservedUpdate, ProjectUpdate, ProjectUpdatesParams,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthChar;

use super::{Action, App, Page, Row, RowId};
use crate::app::host::{DeskRead, DeskReadResult, DeskWrite};
use crate::app::message::Severity;
use crate::app::{InputOwner, Link, OperationError, OperationResult, take_rows};
use crate::worker::Work;

#[derive(Default)]
pub(super) struct Updates {
    cached: HashMap<AgentId, Result<Vec<ProjectUpdate>, String>>,
    due: BTreeSet<AgentId>,
    excerpt_due: BTreeSet<(AgentId, AgentId, DeliveryId)>,
    excerpts: HashMap<(AgentId, DeliveryId), Result<ExcerptContent, String>>,
    rendered_excerpt: Option<ExcerptLayout>,
    detail: Option<ProjectUpdate>,
    advance: Option<AfterAck>,
    last_ack_press: [Option<Instant>; 2],
}

#[derive(Clone, PartialEq, Eq)]
struct ExcerptContent {
    text: String,
    truncated: bool,
}

struct ExcerptLayout {
    lead: AgentId,
    id: DeliveryId,
    width: usize,
    content_rows: usize,
    lines: Vec<Line<'static>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AckKind {
    Selected,
    Visible,
}

// A legacy terminal sends identical bytes for a tap and for a held key.
// A real release immediately re-arms; otherwise require quiet between bursts.
const LEGACY_ACK_QUIET: Duration = Duration::from_secs(1);

impl AckKind {
    fn label(self, compact: bool) -> &'static str {
        match (self, compact) {
            (Self::Selected, false) => "a ack one",
            (Self::Selected, true) => "a one",
            (Self::Visible, false) => "b ack visible",
            (Self::Visible, true) => "b visible",
        }
    }
}

enum AfterAck {
    Visible,
    Selected(Advance),
}

struct Advance {
    page: Page,
    row: RowId,
    settled_at: Timestamp,
}

impl Updates {
    pub(super) fn cancel_advance(&mut self) {
        self.advance = None;
    }
}

fn observed(row: &RowId) -> Option<ObservedUpdate> {
    let RowId::Progress(lead_id, delivery_id) = row else {
        return None;
    };
    Some(ObservedUpdate {
        lead_id: lead_id.clone(),
        delivery_id: delivery_id.clone(),
    })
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
        let prefix = format!("Lead reply · turn {}", update.turn);
        let text = self
            .desk
            .update
            .excerpts
            .get(&(lead.clone(), update.latest.clone()));
        Some(match text.and_then(|r| r.as_ref().ok()) {
            Some(text) => format!("{prefix} · {}", super::preview_line(&text.text)),
            None => prefix,
        })
    }

    pub(super) fn desk_updates_rows(&self) -> Vec<Row> {
        let Some(root) = &self.desk.root else {
            return Vec::new();
        };
        let mut rows = self.desk_requests(root, None);
        for update in self.visible_project_updates() {
            let lead = &update.scope.lead_id;
            let result = self
                .desk
                .update
                .excerpts
                .get(&(lead.clone(), update.latest.clone()));
            let excerpt = match result {
                Some(Ok(text)) => {
                    let line = super::preview_line(&text.text);
                    if line.is_empty() {
                        "Lead settled without text".into()
                    } else {
                        line
                    }
                }
                Some(Err(_)) => "Canonical reply excerpt unavailable".into(),
                None => "Loading canonical reply…".into(),
            };
            rows.push(Row::new(
                RowId::Progress(lead.clone(), update.latest.clone()),
                self.desk_agent_label(lead, 24),
                format!("Progress · turn {}", update.turn),
                excerpt,
            ));
        }
        rows
    }

    pub(super) fn desk_updates_empty(&self) -> &'static str {
        if self.link.state != Link::Up {
            return "Offline · Updates checkpoint not available.";
        }
        match self
            .desk
            .root
            .as_ref()
            .and_then(|root| self.desk.update.cached.get(root))
        {
            None => "Loading progress and checkpoint…",
            Some(Err(_)) => "Updates unavailable. Reopen Updates to refresh.",
            Some(Ok(_)) => "No new progress or pending decisions.",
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
        if self.link.state != Link::Up || !self.director_roots().iter().any(|row| row.id == root) {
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
            self.desk.update.excerpts.retain(|(lead, id), _| {
                rows.iter().any(|row| row.scope.lead_id == *lead && row.latest == *id)
                    || matches!(page.as_ref(), Some(Page::Progress(project, reply)) if lead == project && id == reply)
            });
            if self.desk.page() == Some(&Page::Updates) && self.desk.root.as_ref() == Some(&root) {
                for row in rows {
                    let lead = &row.scope.lead_id;
                    if !self
                        .desk
                        .update
                        .excerpts
                        .contains_key(&(lead.clone(), row.latest.clone()))
                    {
                        self.desk.update.excerpt_due.insert((
                            root.clone(),
                            lead.clone(),
                            row.latest.clone(),
                        ));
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
                .ok_or_else(|| "Exact reply is no longer in the latest history page".into())
        });
        let key = (params.lead_id, id);
        let changed = self.desk.update.excerpts.get(&key) != Some(&result);
        if self
            .desk
            .update
            .rendered_excerpt
            .as_ref()
            .is_some_and(|layout| layout.lead == key.0 && layout.id == key.1)
        {
            self.desk.update.rendered_excerpt = None;
        }
        self.desk.update.excerpts.insert(key, result);
        if changed {
            self.invalidate_desk_paint();
        }
    }

    pub(in crate::app) fn desk_on_updates(&self) -> bool {
        matches!(self.desk.page(), Some(Page::Updates | Page::Progress(_, _)))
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
                    ("j k", "Select a row"),
                    ("Enter", "Open selected row"),
                    ("s", "Open progress excerpt"),
                    ("a", "Ack selected progress and advance"),
                    ("b", "Ack visible progress only"),
                    ("Esc", "Back"),
                ],
            )),
            Page::Progress(lead, id) => {
                const DETAIL_KEYS: &[(&str, &str)] = &[
                    ("a", "Ack if footer shows a"),
                    ("j k", "Scroll excerpt"),
                    ("l", "View lead chat"),
                    ("Esc", "Back to Updates"),
                ];
                // Help owns input now; it cannot use the cleared footer hits
                // as evidence. Omit `a` without a rendered body for this reply
                // and defer to the current footer for viewport eligibility.
                let no_body = self
                    .desk
                    .update
                    .rendered_excerpt
                    .as_ref()
                    .is_none_or(|layout| {
                        layout.lead != *lead || layout.id != *id || layout.content_rows == 0
                    });
                Some(("Progress excerpt", &DETAIL_KEYS[usize::from(no_body)..]))
            }
            _ => None,
        }
    }

    pub(in crate::app) fn desk_update_keys_active(&self) -> bool {
        self.desk_on_updates() && self.input_owner() == InputOwner::Desk
    }

    fn desk_ack_context(&self) -> bool {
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
        self.desk
            .hits
            .retain(|hit| !matches!(hit.action, Action::Acknowledge(..)));
        if !self.desk_ack_context() {
            self.desk.update.cancel_advance();
            if self
                .desk
                .press
                .as_ref()
                .is_some_and(|hit| matches!(hit.action, Action::Acknowledge(..)))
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
        if let Some(director_id) = self.desk.root.clone()
            && self.desk_ack_context()
            && !self.mutation_pending()
        {
            let (one, batch) = match page {
                Page::Updates => {
                    let mut rows = self.desk.hits.iter().filter_map(|hit| match &hit.action {
                        Action::Row(row) => observed(row),
                        _ => None,
                    });
                    let batch = rows.by_ref().take(MAX_UPDATE_ACK_BATCH).collect::<Vec<_>>();
                    let one =
                        self.desk.selected().and_then(observed).filter(|item| {
                            batch.contains(item) || rows.any(|other| &other == item)
                        });
                    (one, batch)
                }
                Page::Progress(lead, id)
                    if excerpt_painted && self.ackable_desk_excerpt(lead, id).is_some() =>
                {
                    (
                        Some(ObservedUpdate {
                            lead_id: lead.clone(),
                            delivery_id: id.clone(),
                        }),
                        Vec::new(),
                    )
                }
                _ => (None, Vec::new()),
            };
            // Preserve two blank cells between independent action labels
            // without extending either hit box. Narrow panes keep one action.
            const ACK_GAP: u16 = 2;
            let selected = one.is_some();
            let both = |compact| {
                AckKind::Visible.label(compact).len()
                    + usize::from(ACK_GAP)
                    + AckKind::Selected.label(compact).len()
            };
            let compact = one.is_some()
                && !batch.is_empty()
                && usize::from(area.width) < both(false)
                || one.is_none() && usize::from(area.width) < AckKind::Visible.label(false).len();
            let batch = if one.is_some() && usize::from(area.width) < both(compact) {
                Vec::new()
            } else {
                batch
            };
            for (kind, rows) in [
                (AckKind::Visible, batch),
                (AckKind::Selected, one.into_iter().collect()),
            ] {
                let label = kind.label(compact);
                let width = label.len() as u16;
                if !rows.is_empty() && area.width >= width {
                    let at = Rect::new(area.right() - width, area.y, width, 1);
                    let params = AckUpdatesParams {
                        director_id: director_id.clone(),
                        observed: rows,
                    };
                    self.desk_line(
                        frame,
                        at,
                        label,
                        "",
                        false,
                        Some(Action::Acknowledge(kind, params)),
                    );
                    let gap = if kind == AckKind::Visible && selected {
                        ACK_GAP
                    } else {
                        1
                    };
                    area.width = area.width.saturating_sub(width + gap);
                }
            }
        }
        if let Page::Progress(lead, _) = page {
            let label = "l lead chat";
            if area.width >= label.len() as u16 {
                area.width = label.len() as u16;
                self.desk_line(
                    frame,
                    area,
                    label,
                    "",
                    false,
                    Some(Action::Lead(lead.clone())),
                );
            }
        } else {
            let hint = if area.width >= 21 {
                "Enter open · s source"
            } else if area.width >= 13 {
                "Enter · s src"
            } else if area.width >= 10 {
                "Enter open"
            } else {
                return;
            };
            self.desk_line(frame, area, hint, "", false, None);
        }
    }

    pub(in crate::app) fn desk_ack_key_released(&mut self, key: KeyEvent) {
        let kind = match key.code {
            KeyCode::Char('a') => AckKind::Selected,
            KeyCode::Char('b') => AckKind::Visible,
            _ => return,
        };
        self.desk.update.last_ack_press[kind as usize] = None;
    }

    pub(super) fn acknowledge_painted_desk_update(&mut self, kind: AckKind, now: Instant) {
        let last = &mut self.desk.update.last_ack_press[kind as usize];
        // A byte-only repeat begun before paint (e.g. a loading excerpt)
        // must not become a fresh acknowledgment when that paint arrives.
        if let Some(previous) = last.replace(now)
            && now.duration_since(previous) < LEGACY_ACK_QUIET
        {
            return;
        }
        if let Some(params) = self.desk.hits.iter().find_map(|hit| match &hit.action {
            Action::Acknowledge(at, params) if *at == kind => Some(params.clone()),
            _ => None,
        }) {
            self.acknowledge_desk_updates(kind, params);
        }
    }

    fn ackable_desk_excerpt(&self, lead: &AgentId, id: &DeliveryId) -> Option<&ProjectUpdate> {
        let opened = self.desk.update.detail.as_ref()?;
        // We can't order opaque delivery IDs. An older excerpt remains
        // eligible only while its original cutoff is unchanged. If another
        // cutoff appeared, it may already cover this excerpt; reopen the list.
        (&opened.scope.lead_id == lead
            && &opened.latest == id
            && self.visible_project_updates().any(|current| {
                current.scope == opened.scope
                    && (current.latest == *id || current.checkpoint == opened.checkpoint)
            }))
        .then_some(opened)
    }

    pub(super) fn acknowledge_desk_updates(&mut self, kind: AckKind, params: AckUpdatesParams) {
        if !self.desk_ack_context() || self.desk.root.as_ref() != Some(&params.director_id) {
            return;
        }
        let Some(page) = self.desk.page().cloned() else {
            return;
        };
        let advance = match (&page, kind, params.observed.as_slice()) {
            (Page::Updates, AckKind::Visible, rows)
                if !rows.is_empty()
                    && rows.iter().all(|item| {
                        self.visible_project_updates().any(|row| {
                            row.scope.lead_id == item.lead_id && row.latest == item.delivery_id
                        })
                    }) =>
            {
                AfterAck::Visible
            }
            (Page::Updates | Page::Progress(_, _), AckKind::Selected, [item]) => {
                let row = RowId::Progress(item.lead_id.clone(), item.delivery_id.clone());
                let detail = matches!(&page, Page::Progress(lead, id) if lead == &item.lead_id && id == &item.delivery_id);
                if !detail
                    && (page != Page::Updates
                        || self.desk.selected() != Some(&row)
                        || !self.desk.selection_visible)
                {
                    return;
                }
                let current = if detail {
                    self.ackable_desk_excerpt(&item.lead_id, &item.delivery_id)
                } else {
                    self.visible_project_updates().find(|update| {
                        update.scope.lead_id == item.lead_id && update.latest == item.delivery_id
                    })
                };
                let Some(current) = current else {
                    return;
                };
                AfterAck::Selected(Advance {
                    page,
                    row,
                    settled_at: current.settled_at,
                })
            }
            _ => return,
        };
        if self.queue(Work::DeskWrite(DeskWrite::Acknowledge(params))) {
            self.desk.update.advance = Some(advance);
            self.invalidate_desk_paint();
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
                if receipts.len() == params.observed.len()
                    && params.observed.iter().all(|row| {
                        receipts
                            .iter()
                            .filter(|result| row.lead_id == result.lead_id)
                            .count()
                            == 1
                    }) =>
            {
                self.notice(Severity::Info, "Progress acknowledged · Inbox unchanged");
                if self.desk.update.detail.as_ref().is_some_and(|opened| {
                    opened.scope.director_id == params.director_id
                        && params.observed.iter().any(|row| {
                            row.lead_id == opened.scope.lead_id && row.delivery_id == opened.latest
                        })
                }) {
                    // Remain in the excerpt if the owner navigated while the
                    // write ran, but don't offer to acknowledge it twice.
                    self.desk.update.detail = None;
                }
                if let Some(Ok(cached)) = self.desk.update.cached.get_mut(&params.director_id) {
                    // The durable cutoff can be ahead of our request if another
                    // client acknowledged it. Leave all other IDs to the refresh.
                    cached.retain(|update| {
                        !params.observed.iter().any(|r| {
                            r.lead_id == update.scope.lead_id && r.delivery_id == update.latest
                        })
                    });
                }
                if self.desk_ack_context() && self.desk.root.as_ref() == Some(&params.director_id) {
                    match advance {
                        Some(AfterAck::Selected(advance))
                            if self.desk.page() == Some(&advance.page)
                                && (advance.page != Page::Updates
                                    || self.desk.selected() == Some(&advance.row))
                                && matches!(params.observed.as_slice(), [row]
                                    if self.desk_verified_lead(&params.director_id, &row.lead_id)) =>
                        {
                            self.advance_desk_update(advance);
                        }
                        Some(AfterAck::Visible)
                            if self.desk.page() == Some(&Page::Updates)
                                && self
                                    .desk
                                    .selected()
                                    .and_then(observed)
                                    .is_some_and(|row| params.observed.contains(&row)) =>
                        {
                            // The selected progress was removed. Leave decisions (or
                            // any still present highlight) alone.
                            self.desk.select(None);
                        }
                        _ => {}
                    }
                }
            }
            Ok(_) => self.desk_write_error(
                "Updates checkpoint",
                params.director_id,
                OperationError::Unconfirmed("Incomplete checkpoint receipt".into()),
                "Refresh Updates to check the stored cutoff.",
            ),
            Err(error) => self.desk_write_error(
                "Updates checkpoint",
                params.director_id,
                error,
                "Refresh Updates to check the stored cutoff.",
            ),
        }
        self.invalidate_desk_paint();
    }

    fn advance_desk_update(&mut self, advance: Advance) {
        let RowId::Progress(lead, _) = advance.row else {
            return;
        };
        let row_id = |update: &ProjectUpdate| {
            RowId::Progress(update.scope.lead_id.clone(), update.latest.clone())
        };
        let after = self
            .visible_project_updates()
            .find(|update| {
                update.settled_at < advance.settled_at
                    || (update.settled_at == advance.settled_at && update.scope.lead_id > lead)
            })
            .map(row_id);
        if matches!(advance.page, Page::Progress(_, _)) {
            if let Some(RowId::Progress(lead, id)) = after {
                // Replace, not push: Esc always returns directly to the list.
                self.load_desk_progress_source(&lead, &id);
                self.desk.pages.pop();
                self.desk
                    .pages
                    .push((Page::Progress(lead.clone(), id.clone()), None));
                let index = self.desk.pages.len().saturating_sub(2);
                if let Some((Page::Updates, selection)) = self.desk.pages.get_mut(index) {
                    *selection = Some(RowId::Progress(lead, id));
                }
                self.desk.reset_render();
                return;
            }
            self.desk_back();
        }
        let next = after.or_else(|| self.visible_project_updates().next().map(row_id));
        self.desk.select(next);
    }

    pub(super) fn desk_open_progress_source(&mut self, lead: AgentId, id: DeliveryId) {
        if self.load_desk_progress_source(&lead, &id) {
            self.desk_open(Page::Progress(lead, id), None, true);
        }
    }

    fn load_desk_progress_source(&mut self, lead: &AgentId, id: &DeliveryId) -> bool {
        let Some(opened) = self
            .visible_project_updates()
            .find(|row| &row.scope.lead_id == lead && &row.latest == id)
            .cloned()
        else {
            return false;
        };
        self.desk.update.detail = Some(opened);
        let key = (lead.clone(), id.clone());
        if let Some(root) = self.desk.root.clone()
            && !self.desk.update.excerpts.contains_key(&key)
        {
            self.desk.update.excerpt_due.insert((root, key.0, key.1));
        }
        true
    }

    pub(super) fn draw_desk_progress(
        &mut self,
        frame: &mut Frame<'_>,
        mut area: Rect,
        lead: &AgentId,
        id: &DeliveryId,
    ) -> bool {
        let label = format!("{} · Lead reply excerpt", self.desk_agent_label(lead, 24));
        self.desk_line(frame, take_rows(&mut area, 1), &label, "", false, None);
        if area.is_empty() {
            return false;
        }
        let excerpt = self.desk.update.excerpts.get(&(lead.clone(), id.clone()));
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
                    0 // Placeholder and truncation note are not reply evidence.
                };
                if text.truncated {
                    if !lines.is_empty() {
                        lines.push(Line::default());
                    }
                    lines.extend(demi_render::wrap::wrap_line(
                        Line::styled("[Indexed excerpt truncated]", demi_render::theme::MUTED),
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
                demi_render::wrap::wrap_line(
                    Line::raw(
                        "Exact indexed excerpt unavailable. Press l to view the lead's chat.",
                    ),
                    usize::from(area.width),
                )
                .len(),
                Some("Exact indexed excerpt unavailable. Press l to view the lead's chat."),
            ),
            None => (
                demi_render::wrap::wrap_line(
                    Line::raw("Loading the exact reply…"),
                    usize::from(area.width),
                )
                .len(),
                Some("Loading the exact reply…"),
            ),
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
                .skip(start)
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
                    _ => Err("Wrong reply history response".into()),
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
