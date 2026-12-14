//! Director-scoped discussions. A draft is local until its exact first send;
//! a display association never supplies a project authority or wire address.
use super::*;
use demi_protocol::topics::{
    DirectorTopicLinkParams, DirectorTopicRenameParams, DirectorTopicStart, DirectorTopicsPage,
    DirectorTopicsParams, TopicOrigin, TopicScopeV2,
};
use std::collections::BTreeMap;

const UNTITLED: &str = "Untitled discussion";
const UNRESOLVED: &str = "Unconfirmed discussion";

type StartSlot = (AgentId, Option<AgentId>);

struct LocalTopic {
    id: TopicId,
    session_guard: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app::desk) enum TopicEdit {
    Rename(DirectorTopicRenameParams),
    Link(DirectorTopicLinkParams),
}

#[derive(Default)]
pub(super) struct DirectorTopics {
    supported: bool,
    pages: HashMap<AgentId, Result<DirectorTopicsPage, String>>,
    list_due: BTreeSet<AgentId>,
    history_due: VecDeque<DirectorTopicHistoryParams>,
    local: HashMap<StartSlot, LocalTopic>,
    // An unresolved first send is reviewable by exact ID, but never reused
    // as the start slot. A new explicit n can open an independent draft.
    unresolved: BTreeMap<TopicId, StartSlot>,
    pending: Option<(TopicEdit, u64)>,
}

impl App {
    pub(in crate::app) fn set_director_topics_available(&mut self, available: bool) {
        let director = &mut self.desk.topics.director;
        if director.supported != available {
            director.supported = available;
            director.pages.clear();
            director.list_due.clear();
            director.history_due.clear();
        }
    }

    pub(in crate::app) fn director_topics_available(&self) -> bool {
        self.desk.topics.director.supported
    }

    pub(in crate::app) fn can_start_general_topic(&self) -> bool {
        self.director_topics_available()
            && self.link.state == Link::Up
            && !self.desk_is_open()
            && self.active_topic().is_none()
            && matches!(self.focus, Focus::Transcript | Focus::Input)
            && self.selected.is_some()
            && self.selected == self.desk_root()
    }

    pub(in crate::app) fn load_director_topics(&mut self, root: &AgentId) {
        if self.director_topics_available() {
            self.desk.topics.director.list_due.insert(root.clone());
        }
    }

    pub(super) fn director_topic_work(&mut self) -> Option<Work> {
        let director = &mut self.desk.topics.director;
        director
            .history_due
            .pop_front()
            .map(DeskRead::DirectorHistory)
            .or_else(|| {
                let director_id = director.list_due.pop_first()?;
                Some(DeskRead::DirectorTopics(DirectorTopicsParams {
                    director_id,
                }))
            })
            .map(Work::DeskRead)
    }

    pub(super) fn request_director_history(
        &mut self,
        director_id: AgentId,
        topic_id: TopicId,
        older: bool,
    ) {
        if !self.director_topics_available() {
            return;
        }
        let Some(before) = self.history_boundary(&topic_id, older) else {
            return;
        };
        let params = DirectorTopicHistoryParams {
            director_id,
            topic_id,
            before,
        };
        let due = &mut self.desk.topics.director.history_due;
        if !due.contains(&params) {
            due.push_back(params);
        }
    }

    pub(in crate::app::desk) fn director_topics_loaded(
        &mut self,
        params: DirectorTopicsParams,
        result: Result<DirectorTopicsPage, String>,
    ) {
        let root = params.director_id;
        if self.link.state != Link::Up
            || !self.director_topics_available()
            || self.director_root_for(&root).as_ref() != Some(&root)
        {
            return;
        }
        let result = result.map(|mut page| {
            let mut seen = BTreeSet::new();
            let mut duplicate = BTreeSet::new();
            for topic in &page.topics {
                if !seen.insert(topic.id.clone()) {
                    duplicate.insert(topic.id.clone());
                }
            }
            page.topics.retain(|topic| {
                topic.director_id == root
                    && !duplicate.contains(&topic.id)
                    && self.topic_origin_live(topic)
            });
            for topic in &mut page.topics {
                if topic
                    .linked_lead_id
                    .as_ref()
                    .is_some_and(|lead| !self.desk_verified_lead(&root, lead))
                {
                    topic.linked_lead_id = None;
                }
            }
            page
        });
        if let Ok(page) = &result {
            // Reconcile only the same immutable discussion. The current view,
            // its draft and current scope stay put even after a metadata write.
            let updated = self
                .active_topic()
                .filter(|t| t.v2 && t.director == root)
                .and_then(|active| {
                    page.topics
                        .iter()
                        .find(|topic| {
                            topic.id == active.id
                                && Self::origin_lead(&topic.origin) == active.lead.as_ref()
                        })
                        .cloned()
                });
            if let Some(topic) = updated
                && let Some(active) = &mut self.desk.topics.active
            {
                active.subject = safe_inline(&topic.title);
                active.linked_lead = topic.linked_lead_id;
            }
            // A confirmed record ends the start slot even after a lost send
            // reply; the exact ID, draft, and outstanding operation stay put.
            self.desk
                .topics
                .director
                .local
                .retain(|(director, origin), local| {
                    director != &root
                        || !page.topics.iter().any(|topic| {
                            topic.id == local.id
                                && Self::origin_lead(&topic.origin) == origin.as_ref()
                        })
                });
        }
        let changed = self.desk.topics.director.pages.get(&root) != Some(&result);
        if changed
            && self.desk.root.as_ref() == Some(&root)
            && matches!(
                self.desk.page(),
                Some(
                    Page::Projects
                        | Page::Overview(_)
                        | Page::RenameTopic(_, _)
                        | Page::LinkTopic(_)
                        | Page::ConfirmTopicLink(_, _)
                )
            )
        {
            self.invalidate_desk_paint();
        }
        self.dirty |= changed;
        self.desk.topics.director.pages.insert(root, result);
    }

    fn origin_lead(origin: &TopicOrigin) -> Option<&AgentId> {
        match origin {
            TopicOrigin::Director => None,
            TopicOrigin::Project { lead_id } => Some(lead_id),
        }
    }

    fn topic_origin_live(&self, topic: &DirectorTopic) -> bool {
        self.director_root_for(&topic.director_id).as_ref() == Some(&topic.director_id)
            && Self::origin_lead(&topic.origin)
                .is_none_or(|lead| self.desk_verified_lead(&topic.director_id, lead))
    }

    fn director_page(&self, root: &AgentId) -> Option<&DirectorTopicsPage> {
        self.desk.topics.director.pages.get(root)?.as_ref().ok()
    }

    fn director_topic_belongs_to(&self, topic: &DirectorTopic, project: Option<&AgentId>) -> bool {
        let origin = Self::origin_lead(&topic.origin);
        self.topic_origin_live(topic)
            && match project {
                None => origin.is_none(),
                Some(lead) => {
                    self.desk_verified_lead(&topic.director_id, lead)
                        && (origin == Some(lead) || topic.linked_lead_id.as_ref() == Some(lead))
                }
            }
    }

    fn director_topics_in<'a>(
        &'a self,
        root: &'a AgentId,
        project: Option<&'a AgentId>,
    ) -> impl Iterator<Item = &'a DirectorTopic> {
        self.director_page(root)
            .into_iter()
            .flat_map(|page| page.topics.iter())
            .filter(move |topic| self.director_topic_belongs_to(topic, project))
    }

    pub(in crate::app::desk) fn director_topic_rows(&self, project: Option<&AgentId>) -> Vec<Row> {
        let Some(root) = self.desk.root.as_ref() else {
            return Vec::new();
        };
        let topics = self.director_topics_in(root, project);
        let known: BTreeSet<_> = self
            .director_topics_in(root, project)
            .map(|topic| &topic.id)
            .collect();
        let mut rows: Vec<_> = topics
            .map(|topic| {
                let mut detail = topic
                    .linked_lead_id
                    .as_ref()
                    .filter(|lead| self.desk_verified_lead(root, lead))
                    .map_or_else(String::new, |lead| {
                        format!("Linked · {}", self.desk_agent_label(lead, 14))
                    });
                let draft = if self.topic_draft_present(&topic.id) {
                    "Draft held"
                } else if self.desk.topics.stashes.contains_key(&topic.id) {
                    "Draft stashed"
                } else {
                    ""
                };
                if !draft.is_empty() {
                    if !detail.is_empty() {
                        detail.push_str(" · ");
                    }
                    detail.push_str(draft);
                }
                if self.topic_has_unknown_send(&topic.id) && detail.is_empty() {
                    detail = "Send unconfirmed · check history".into();
                }
                Row::new(
                    RowId::Topic(topic.id.clone()),
                    safe_inline(&topic.title),
                    format!("Topic {}", topic_tag(&topic.id)),
                    detail,
                )
            })
            .collect();
        rows.extend(
            self.desk
                .topics
                .director
                .unresolved
                .iter()
                .rev()
                .filter(|(id, (director, lead))| {
                    director == root
                        && lead.as_ref() == project
                        && !known.contains(id)
                        && lead
                            .as_ref()
                            .is_none_or(|lead| self.desk_verified_lead(root, lead))
                })
                .map(|(id, _)| {
                    Row::new(
                        RowId::Topic(id.clone()),
                        UNRESOLVED,
                        format!("Topic {}", topic_tag(id)),
                        "Check history · no retry",
                    )
                }),
        );
        rows
    }

    pub(in crate::app::desk) fn local_topic_has_text(&self, project: Option<&AgentId>) -> bool {
        self.desk_root()
            .and_then(|root| {
                self.desk
                    .topics
                    .director
                    .local
                    .get(&(root, project.cloned()))
            })
            .is_some_and(|local| {
                self.topic_draft_present(&local.id)
                    || self.desk.topics.stashes.contains_key(&local.id)
            })
    }

    pub(super) fn director_topic_has_draft(&self, project: Option<&AgentId>) -> bool {
        let Some(root) = self.desk_root() else {
            return false;
        };
        self.director_topics_in(&root, project).any(|topic| {
            self.topic_draft_present(&topic.id) || self.desk.topics.stashes.contains_key(&topic.id)
        }) || self.local_topic_has_text(project)
            || self
                .desk
                .topics
                .director
                .unresolved
                .iter()
                .any(|(id, (director, lead))| {
                    director == &root
                        && lead.as_ref() == project
                        && (self.topic_draft_present(id)
                            || self.desk.topics.stashes.contains_key(id))
                })
    }

    pub(super) fn director_topics_status(&self, project: Option<&AgentId>) -> &'static str {
        let Some(root) = self.desk_root() else {
            return "Director unavailable";
        };
        match self.desk.topics.director.pages.get(&root) {
            None => "Checking discussions…",
            Some(Err(_)) => "Discussions unavailable · reopen to refresh",
            Some(Ok(_)) if self.director_topics_in(&root, project).next().is_none() => {
                "No discussions yet · n starts one"
            }
            _ => "Topics share the director’s session",
        }
    }

    pub(super) fn move_to_unresolved_topic(&mut self, id: &TopicId) {
        let director = &mut self.desk.topics.director;
        let slot = director
            .local
            .iter()
            .find(|(_, local)| &local.id == id)
            .map(|(key, _)| key.clone());
        if let Some(slot) = slot {
            director.local.remove(&slot);
            director.unresolved.insert(id.clone(), slot);
        }
    }

    pub(super) fn finish_unresolved_topic(&mut self, id: &TopicId) {
        self.desk.topics.director.unresolved.remove(id);
    }

    fn topic_has_unknown_send(&self, id: &TopicId) -> bool {
        self.desk
            .topics
            .unconfirmed
            .get(id)
            .is_some_and(|operations| !operations.is_empty())
    }

    pub(in crate::app::desk) fn local_topic_title(&self, id: &TopicId) -> Option<&'static str> {
        if self.desk.topics.director.unresolved.contains_key(id) {
            Some(UNRESOLVED)
        } else {
            self.is_local_director_topic(id).then_some(UNTITLED)
        }
    }

    pub(super) fn is_local_director_topic(&self, id: &TopicId) -> bool {
        self.desk
            .topics
            .director
            .local
            .values()
            .any(|local| &local.id == id)
    }

    pub(super) fn finish_local_director_topic(&mut self, id: &TopicId) {
        self.desk
            .topics
            .director
            .local
            .retain(|_, local| &local.id != id);
    }

    pub(in crate::app) fn start_director_discussion(&mut self, project: Option<AgentId>) {
        if !self.director_topics_available() || self.link.state != Link::Up {
            self.notice(
                Severity::Warning,
                "Director topics unavailable · no message sent",
            );
            return;
        }
        let Some(root) = self.desk_root() else {
            return;
        };
        if project
            .as_ref()
            .is_some_and(|lead| !self.desk_verified_lead(&root, lead))
        {
            return;
        }
        let key = (root.clone(), project.clone());
        let id = if let Some(local) = self.desk.topics.director.local.get(&key) {
            local.id.clone()
        } else {
            let id = match crate::operation_id::new_id() {
                Ok(id) => TopicId(id),
                Err(error) => {
                    self.notice(Severity::Error, error);
                    return;
                }
            };
            let session_guard = self
                .director_page(&root)
                .map(|page| page.session_guard.clone());
            self.desk.topics.director.local.insert(
                key,
                LocalTopic {
                    id: id.clone(),
                    session_guard,
                },
            );
            id
        };
        self.load_director_topics(&root);
        self.open_topic_editor(
            ActiveTopic {
                director: root,
                lead: project.clone(),
                id,
                subject: UNTITLED.into(),
                linked_lead: None,
                return_lead: project,
                v2: true,
            },
            true,
        );
    }

    pub(super) fn local_director_topic_hint(&self, topic: &ActiveTopic) -> &'static str {
        let director = &self.desk.topics.director;
        if director
            .local
            .get(&(topic.director.clone(), topic.lead.clone()))
            .is_some_and(|local| local.id == topic.id && local.session_guard.is_some())
            || self.director_page(&topic.director).is_some()
        {
            "Your first message names this topic."
        } else if director
            .pages
            .get(&topic.director)
            .is_some_and(Result::is_err)
        {
            "Director session unavailable · r refresh"
        } else {
            "Checking director session…"
        }
    }

    pub(super) fn director_send_route(&mut self, topic: &ActiveTopic) -> Option<TopicSendRoute> {
        if !self.director_topics_available() {
            self.notice(
                Severity::Warning,
                "Director topics unavailable · draft kept",
            );
            return None;
        }
        let key = (topic.director.clone(), topic.lead.clone());
        let current_guard = self
            .director_page(&topic.director)
            .map(|page| page.session_guard.clone());
        let create = if let Some(local) = self
            .desk
            .topics
            .director
            .local
            .get_mut(&key)
            .filter(|local| local.id == topic.id)
        {
            let Some(session_guard) = local.session_guard.clone().or(current_guard) else {
                self.load_director_topics(&topic.director);
                self.notice(
                    Severity::Info,
                    "Checking director session · draft kept; press Enter again",
                );
                return None;
            };
            local.session_guard = Some(session_guard.clone());
            Some(DirectorTopicStart {
                session_guard,
                origin: topic.lead.clone().map_or(TopicOrigin::Director, |lead_id| {
                    TopicOrigin::Project { lead_id }
                }),
            })
        } else {
            None
        };
        Some(TopicSendRoute::Director {
            director: topic.director.clone(),
            create,
        })
    }

    pub(in crate::app) fn open_topic_link_v2(
        &mut self,
        scope: &TopicScopeV2,
        id: &TopicId,
    ) -> bool {
        if self.selected.as_ref() != Some(&scope.director_id)
            || self.desk_root().as_ref() != Some(&scope.director_id)
        {
            return false;
        }
        if !self.director_topics_available() {
            return scope.lead_id.as_ref().is_some_and(|lead_id| {
                self.open_topic_link(
                    &TopicScope {
                        director_id: scope.director_id.clone(),
                        lead_id: lead_id.clone(),
                    },
                    id,
                )
            });
        }
        if scope
            .lead_id
            .as_ref()
            .is_some_and(|lead| !self.desk_verified_lead(&scope.director_id, lead))
        {
            return false;
        }
        let topic = self
            .director_page(&scope.director_id)
            .and_then(|page| {
                page.topics.iter().find(|topic| {
                    &topic.id == id
                        && Self::origin_lead(&topic.origin) == scope.lead_id.as_ref()
                        && self.topic_origin_live(topic)
                })
            })
            .cloned();
        self.load_director_topics(&scope.director_id);
        // Project-origin links still land in that project's Overview, just as
        // on v1. Director-origin links can open directly when the exact
        // independently addressed topic is already known.
        if let Some(topic) = topic
            && scope.lead_id.is_none()
        {
            self.open_verified_topic(topic, None);
        } else {
            let page = scope.lead_id.clone().map_or(Page::Projects, Page::Overview);
            self.desk_open(page, Some(RowId::Topic(id.clone())), true);
        }
        true
    }

    fn open_verified_topic(&mut self, topic: DirectorTopic, return_lead: Option<AgentId>) {
        self.open_topic_editor(
            ActiveTopic {
                director: topic.director_id,
                lead: Self::origin_lead(&topic.origin).cloned(),
                id: topic.id,
                subject: safe_inline(&topic.title),
                linked_lead: topic.linked_lead_id,
                return_lead,
                v2: true,
            },
            false,
        );
    }

    pub(super) fn activate_director_topic(&mut self, id: &TopicId) {
        let (Some(root), Some(page)) = (self.desk.root.as_ref(), self.desk.page()) else {
            return;
        };
        let project = match page {
            Page::Projects => None,
            Page::Overview(lead) => Some(lead.clone()),
            _ => return,
        };
        let topic = self
            .director_topics_in(root, project.as_ref())
            .find(|topic| &topic.id == id)
            .cloned();
        if let Some(topic) = topic {
            self.open_verified_topic(topic, project);
        } else if self.desk.topics.director.unresolved.get(id)
            == Some(&(root.clone(), project.clone()))
            && project
                .as_ref()
                .is_none_or(|lead| self.desk_verified_lead(root, lead))
        {
            self.open_topic_editor(
                ActiveTopic {
                    director: root.clone(),
                    lead: project.clone(),
                    id: id.clone(),
                    subject: UNRESOLVED.into(),
                    linked_lead: None,
                    return_lead: project,
                    v2: true,
                },
                false,
            );
        }
    }

    pub(super) fn known_director_topic(&self, id: &TopicId) -> Option<&DirectorTopic> {
        self.desk
            .topics
            .director
            .pages
            .values()
            .filter_map(|page| page.as_ref().ok())
            .flat_map(|page| &page.topics)
            .find(|topic| &topic.id == id)
    }

    fn desk_current_topic(&self, id: &TopicId) -> Option<&DirectorTopic> {
        let root = self.desk.root.as_ref()?;
        self.director_page(root)?
            .topics
            .iter()
            .find(|topic| &topic.id == id && self.topic_origin_live(topic))
    }

    fn painted_selected_topic(&self) -> Option<&DirectorTopic> {
        if !self.director_topics_available()
            || !self.desk.selection_visible
            || self.link.state != Link::Up
        {
            return None;
        }
        let RowId::Topic(id) = self.desk.selected()? else {
            return None;
        };
        let topic = self.desk_current_topic(id)?;
        let project = match self.desk.page()? {
            Page::Projects => None,
            Page::Overview(lead) => Some(lead),
            _ => return None,
        };
        self.desk
            .hits
            .iter()
            .any(|hit| hit.action == super::super::Action::Row(RowId::Topic(id.clone())))
            .then_some(topic)
            .filter(|topic| self.director_topic_belongs_to(topic, project))
    }

    pub(in crate::app::desk) fn can_rename_selected_topic(&self) -> bool {
        self.painted_selected_topic().is_some()
    }

    pub(in crate::app::desk) fn can_link_selected_topic(&self) -> bool {
        self.painted_selected_topic().is_some_and(Self::linkable)
    }

    fn linkable(topic: &DirectorTopic) -> bool {
        topic.origin == TopicOrigin::Director && topic.linked_lead_id.is_none()
    }

    pub(in crate::app::desk) fn open_topic_rename(&mut self) {
        let Some(topic) = self.painted_selected_topic().cloned() else {
            return;
        };
        self.desk_open(Page::RenameTopic(topic.id, topic.title.clone()), None, true);
        self.clear_topic_subject();
        self.desk.topics.subject.set_text(&topic.title);
    }

    pub(in crate::app::desk) fn open_topic_link_picker(&mut self) {
        let Some(topic) = self
            .painted_selected_topic()
            .filter(|topic| Self::linkable(topic))
        else {
            return;
        };
        self.desk_open(Page::LinkTopic(topic.id.clone()), None, true);
        self.clear_topic_subject();
    }

    pub(in crate::app::desk) fn topic_link_rows(&self, id: &TopicId) -> Vec<Row> {
        let Some(topic) = self
            .desk_current_topic(id)
            .filter(|topic| Self::linkable(topic))
        else {
            return Vec::new();
        };
        self.agents
            .iter()
            .filter(|row| self.desk_verified_lead(&topic.director_id, &row.id))
            .map(|row| {
                Row::new(
                    RowId::Lead(row.id.clone()),
                    self.desk_agent_label(&row.id, 28),
                    "",
                    "Verified project",
                )
            })
            .collect()
    }

    pub(in crate::app::desk) fn review_topic_link(&mut self, topic_id: TopicId, lead: AgentId) {
        let Some(topic) = self
            .desk_current_topic(&topic_id)
            .filter(|topic| Self::linkable(topic))
        else {
            return;
        };
        if self.desk_verified_lead(&topic.director_id, &lead) {
            self.desk_open(Page::ConfirmTopicLink(topic_id, lead), None, true);
        }
    }

    pub(in crate::app::desk) fn topic_link_review(
        &self,
        id: &TopicId,
        lead: &AgentId,
    ) -> Option<(String, String)> {
        let topic = self
            .desk_current_topic(id)
            .filter(|topic| Self::linkable(topic))?;
        self.desk_verified_lead(&topic.director_id, lead)
            .then(|| (safe_inline(&topic.title), self.desk_agent_label(lead, 29)))
    }

    pub(in crate::app::desk) fn draw_topic_link_review(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        id: &TopicId,
        lead: &AgentId,
    ) {
        let lines = if let Some((title, project)) = self.topic_link_review(id, lead) {
            vec![
                Line::raw(format!("Topic: {title}")),
                Line::raw(format!("Project: {project}")),
                Line::raw("Show this discussion under the project."),
                Line::raw("Recipient and history stay the same."),
            ]
        } else {
            vec![Line::raw("This topic or project is no longer available.")]
        };
        let lines: Vec<_> = lines
            .into_iter()
            .flat_map(|line| demi_render::wrap::wrap_line(line, usize::from(area.width)))
            .collect();
        frame.render_widget(Paragraph::new(lines), area);
    }

    pub(in crate::app::desk) fn confirm_topic_link(&mut self, id: TopicId, lead: AgentId) {
        let Some(topic) = self
            .desk_current_topic(&id)
            .filter(|topic| Self::linkable(topic))
        else {
            return;
        };
        if self.desk.page() != Some(&Page::ConfirmTopicLink(id.clone(), lead.clone()))
            || !self.desk_verified_lead(&topic.director_id, &lead)
        {
            return;
        }
        self.queue_topic_edit(TopicEdit::Link(DirectorTopicLinkParams {
            director_id: topic.director_id.clone(),
            topic_id: id,
            lead_id: Some(lead),
            expected_lead_id: None,
        }));
    }

    pub(super) fn rename_title_changed(&self) -> bool {
        let Some(Page::RenameTopic(id, expected)) = self.desk.page() else {
            return false;
        };
        self.desk_current_topic(id)
            .is_some_and(|topic| &topic.title != expected)
    }

    pub(super) fn rename_desk_topic(&mut self, id: &TopicId, expected_title: String) {
        let Some(topic) = self.desk_current_topic(id) else {
            return;
        };
        if topic.title != expected_title {
            self.notice(
                Severity::Warning,
                "Title changed · reopen rename to review it",
            );
            return;
        }
        let title = self.desk.topics.subject.text().trim().to_owned();
        if title.is_empty()
            || title.len() > MAX_TOPIC_TITLE_BYTES
            || title.chars().any(char::is_control)
        {
            self.notice(
                Severity::Warning,
                format!("Use a single-line title (1–{MAX_TOPIC_TITLE_BYTES} bytes)"),
            );
            return;
        }
        self.queue_topic_edit(TopicEdit::Rename(DirectorTopicRenameParams {
            director_id: topic.director_id.clone(),
            topic_id: id.clone(),
            title,
            expected_title,
        }));
    }

    pub(in crate::app::desk) fn is_topic_metadata_pending(&self) -> bool {
        self.desk.topics.director.pending.is_some()
    }

    fn queue_topic_edit(&mut self, edit: TopicEdit) {
        if !self.director_topics_available()
            || self.link.state != Link::Up
            || self.is_topic_metadata_pending()
        {
            self.notice(
                Severity::Warning,
                "Topic changes unavailable · no change sent",
            );
            return;
        }
        let request = match &edit {
            TopicEdit::Rename(params) => DeskWrite::RenameTopic(params.clone()),
            TopicEdit::Link(params) => DeskWrite::LinkTopic(params.clone()),
        };
        if self.queue(Work::DeskWrite(request)) {
            self.desk.topics.director.pending = Some((edit, self.desk.topics.subject_visit));
        }
    }

    pub(in crate::app::desk) fn complete_topic_edit(
        &mut self,
        edit: TopicEdit,
        result: OperationResult<DirectorTopic>,
    ) {
        let live = self
            .desk
            .topics
            .director
            .pending
            .take()
            .is_some_and(|(pending, visit)| {
                pending == edit && visit == self.desk.topics.subject_visit
            });
        let (root, id, page) = match &edit {
            TopicEdit::Rename(p) => (
                &p.director_id,
                &p.topic_id,
                Page::RenameTopic(p.topic_id.clone(), p.expected_title.clone()),
            ),
            TopicEdit::Link(p) => (
                &p.director_id,
                &p.topic_id,
                Page::ConfirmTopicLink(
                    p.topic_id.clone(),
                    p.lead_id.clone().expect("only link offered"),
                ),
            ),
        };
        let result = result.and_then(|topic| {
            if &topic.director_id == root
                && &topic.id == id
                && match &edit {
                    TopicEdit::Rename(p) => topic.title == p.title,
                    TopicEdit::Link(p) => {
                        topic.origin == TopicOrigin::Director && topic.linked_lead_id == p.lead_id
                    }
                }
            {
                Ok(())
            } else {
                Err(OperationError::Unconfirmed(
                    "Topic change receipt does not match its target".into(),
                ))
            }
        });
        self.load_director_topics(root);
        match result {
            Ok(()) => {
                if live
                    && self.desk_is_open()
                    && self.desk.root.as_ref() == Some(root)
                    && self.desk.page() == Some(&page)
                {
                    self.desk_back();
                    if matches!(edit, TopicEdit::Link(_)) {
                        self.desk_back();
                    }
                }
                self.notice(
                    Severity::Info,
                    match edit {
                        TopicEdit::Rename(_) => "Discussion renamed",
                        TopicEdit::Link(_) => "Discussion linked · recipient unchanged",
                    },
                );
            }
            Err(error) => self.desk_write_error(
                "topic change",
                root.clone(),
                error,
                "Check the topic in the Desk before trying again.",
            ),
        }
    }
}
