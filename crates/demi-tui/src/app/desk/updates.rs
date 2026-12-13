//! Updates are an independent lane: the daemon indexes changes since its
//! checkpoint, while the UI acknowledges only canonical IDs actually painted.
use std::collections::{BTreeSet, HashMap};

use demi_protocol::ids::{AgentId, DeliveryId};
use demi_protocol::project::{LeadRepliesParams, LeadReplyHistoryPage};
use demi_protocol::topics::{
    AckUpdatesParams, MAX_UPDATE_ACK_BATCH, ObservedUpdate, ProjectUpdate, ProjectUpdatesParams,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::{App, Page, Row, RowId, safe_inline};
use crate::app::host::{DeskRead, DeskReadResult, DeskWrite};
use crate::app::message::Severity;
use crate::app::{Link, OperationError, OperationResult, take_rows};
use crate::worker::Work;

#[derive(Default)]
pub(super) struct Updates {
    cached: HashMap<AgentId, Result<Vec<ProjectUpdate>, String>>,
    due: BTreeSet<AgentId>,
    excerpt_due: BTreeSet<(AgentId, AgentId, DeliveryId)>,
    excerpts: HashMap<(AgentId, DeliveryId), Result<String, String>>,
    painted: Option<AckUpdatesParams>,
}

impl Updates {
    pub(super) fn clear_paint(&mut self) {
        self.painted = None;
    }
}

impl App {
    pub(in crate::app) fn refresh_desk_updates(&mut self, root: &AgentId) {
        self.desk.update.due.insert(root.clone());
    }

    pub(in crate::app) fn refresh_visible_desk_updates(&mut self) {
        if let Some(root) = self.desk_root() {
            self.refresh_desk_updates(&root);
        }
        if let Some(lead) = self.active_topic().map(|topic| topic.lead.clone()) {
            self.load_desk_topics(&lead);
        }
        self.refresh_active_topic(false);
    }

    pub(in crate::app) fn desk_update_count(&self) -> Option<usize> {
        if self.link.state != Link::Up {
            return None;
        }
        let root = self.desk_root()?;
        let rows = self.desk.update.cached.get(&root)?.as_ref().ok()?;
        Some(
            rows.iter()
                .filter(|update| self.desk_verified_lead(&root, &update.scope.lead_id))
                .count(),
        )
    }

    fn visible_project_updates(&self) -> impl Iterator<Item = &ProjectUpdate> {
        self.desk.root.as_ref().into_iter().flat_map(move |root| {
            self.desk
                .update
                .cached
                .get(root)
                .into_iter()
                .filter_map(|result| result.as_ref().ok())
                .flatten()
                .filter(move |update| {
                    &update.scope.director_id == root
                        && self.desk_verified_lead(root, &update.scope.lead_id)
                })
        })
    }

    /// A Desk preview can use an already loaded excerpt only for the same
    /// director, lead and latest delivery. Merely displaying it isn't a receipt.
    pub(super) fn desk_latest_update(&self, lead: &AgentId) -> Option<String> {
        if self.link.state != Link::Up {
            return None;
        }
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
            Some(text) => format!("{prefix} · {}", super::preview_line(text)),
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
                    let line = super::preview_line(text);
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
        self.desk.update.cached.insert(root, result);
        self.invalidate_desk_paint();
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
                    if reply.truncated {
                        format!("{}\n[Indexed excerpt truncated]", reply.text)
                    } else {
                        reply.text
                    }
                })
                .ok_or_else(|| "Exact reply is no longer in the latest history page".into())
        });
        self.desk
            .update
            .excerpts
            .insert((params.lead_id, id), result);
        self.invalidate_desk_paint();
    }

    pub(super) fn capture_desk_updates(&mut self) {
        let Some(director_id) = self.desk.root.clone() else {
            return;
        };
        if self.link.state != Link::Up {
            return;
        }
        let observed = self
            .desk
            .hits
            .iter()
            .filter_map(|hit| match &hit.action {
                super::Action::Row(RowId::Progress(lead, delivery)) => Some(ObservedUpdate {
                    lead_id: lead.clone(),
                    delivery_id: delivery.clone(),
                }),
                _ => None,
            })
            .take(MAX_UPDATE_ACK_BATCH)
            .collect::<Vec<_>>();
        if !observed.is_empty() {
            self.desk.update.painted = Some(AckUpdatesParams {
                director_id,
                observed,
            });
        }
    }

    pub(super) fn acknowledge_desk_updates(&mut self) {
        if self.desk.page() != Some(&Page::Updates)
            || self.link.state != Link::Up
            || !self
                .desk
                .hits
                .iter()
                .any(|hit| hit.action == super::Action::Acknowledge)
        {
            return;
        }
        let Some(params) = self.desk.update.painted.take() else {
            self.notice(
                Severity::Info,
                "No visible progress checkpoint to acknowledge",
            );
            return;
        };
        if !self.queue(Work::DeskWrite(DeskWrite::Acknowledge(params.clone()))) {
            self.desk.update.painted = Some(params);
        }
    }

    pub(super) fn desk_ack_done(
        &mut self,
        params: AckUpdatesParams,
        result: OperationResult<Vec<ObservedUpdate>>,
    ) {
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
                self.notice(
                    Severity::Info,
                    "Visible progress acknowledged · Inbox and New unchanged",
                );
                if let Some(Ok(cached)) = self.desk.update.cached.get_mut(&params.director_id) {
                    cached.retain(|update| {
                        !receipts.iter().any(|r| {
                            r.lead_id == update.scope.lead_id && r.delivery_id == update.latest
                        })
                    });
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

    pub(super) fn desk_open_progress_source(&mut self, lead: AgentId, id: DeliveryId) {
        let Some(root) = self.desk.root.clone() else {
            return;
        };
        if !self
            .visible_project_updates()
            .any(|row| row.scope.lead_id == lead && row.latest == id)
        {
            return;
        }
        if !self
            .desk
            .update
            .excerpts
            .contains_key(&(lead.clone(), id.clone()))
        {
            self.desk
                .update
                .excerpt_due
                .insert((root, lead.clone(), id.clone()));
        }
        self.desk_open(Page::Progress(lead, id), None, true);
    }

    pub(super) fn draw_desk_progress(
        &mut self,
        frame: &mut Frame<'_>,
        mut area: Rect,
        lead: &AgentId,
        id: &DeliveryId,
    ) {
        let label = format!("{} · Lead reply excerpt", self.desk_agent_label(lead, 24));
        self.desk_line(frame, take_rows(&mut area, 1), &label, "", false, None);
        if area.is_empty() {
            return;
        }
        let content = match self.desk.update.excerpts.get(&(lead.clone(), id.clone())) {
            Some(Ok(text)) => text
                .lines()
                .map(|line| Line::raw(safe_inline(line)))
                .collect(),
            Some(Err(_)) => vec![Line::raw(
                "Exact indexed excerpt unavailable. Press l to view the lead's chat.",
            )],
            None => vec![Line::raw("Loading the exact reply…")],
        };
        let lines = content
            .into_iter()
            .flat_map(|line| demi_render::wrap::wrap_line(line, usize::from(area.width)))
            .collect::<Vec<_>>();
        let height = usize::from(area.height);
        self.desk.scroll = self.desk.scroll.min(lines.len().saturating_sub(height));
        frame.render_widget(
            Paragraph::new(
                lines
                    .into_iter()
                    .skip(self.desk.scroll)
                    .take(height)
                    .collect::<Vec<_>>(),
            ),
            area,
        );
    }

    pub(in crate::app) fn desk_read_done(
        &mut self,
        request: DeskRead,
        result: Result<DeskReadResult, String>,
    ) {
        use DeskRead as Q;
        use DeskReadResult as R;
        match request {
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
        }
    }
}
