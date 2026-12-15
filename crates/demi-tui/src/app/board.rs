use super::feedback_layout::{PaneFeedback, form_issue};
use super::message::Severity;
use super::{App, BoardRead, BoardReadResult, scroll_into_view, tree::row_forest};
use demi_protocol::board::{
    BoardPage, BoardPost, BoardThreadPage, BoardThreadParams, BoardThreadsParams, BoardTopic,
    RepoBoard, RepoBoardId, RepoThreadParams, RepoThreadSummary, RepoThreadsParams, ThreadId,
};
use demi_protocol::ids::AgentId;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

#[derive(Default)]
pub(super) struct BoardState {
    parent: Option<AgentId>,
    parent_name: String,
    repo: Option<RepoBoardId>,
    repos: Vec<RepoBoard>,
    generation: u64,
    screen: Screen,
    request: Option<BoardRead>,
    query_due: bool,
    loading: bool,
    confirmed_page: bool,
    error: Option<String>,
    list: Vec<RepoThreadSummary>,
    list_next: Option<String>,
    list_view: BoardViewport,
    detail: Option<ThreadDetail>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Screen {
    #[default]
    Closed,
    Repos,
    Threads,
    Thread,
}

#[derive(Default)]
struct ThreadDetail {
    summary: Option<RepoThreadSummary>,
    root: Option<BoardPost>,
    replies: Vec<BoardPost>,
    next: Option<String>,
    viewport: BoardViewport,
}

/// Thread detail can pan without changing the item under Enter.
#[derive(Default)]
struct BoardViewport {
    selected: usize,
    scroll: usize,
    browsing: bool,
    selection_hidden: bool,
    wheel_unpainted: bool,
}

impl BoardState {
    pub(super) fn is_open(&self) -> bool {
        self.screen != Screen::Closed
    }

    pub(super) fn take_due(&mut self) -> Option<(u64, BoardRead)> {
        if !self.query_due {
            return None;
        }
        self.query_due = false;
        self.request
            .clone()
            .map(|request| (self.generation, request))
    }

    pub(super) fn retry_due(&mut self) {
        if self.is_open() && self.request.is_some() {
            self.query_due = true;
        }
    }

    fn start(&mut self, request: BoardRead) {
        self.generation = self.generation.wrapping_add(1);
        self.request = Some(request);
        self.query_due = true;
        self.loading = true;
        self.error = None;
    }

    fn threads_request(&self, after: Option<String>) -> BoardRead {
        if let Some(repo_id) = &self.repo {
            return BoardRead::RepoThreads(RepoThreadsParams {
                repo_id: repo_id.clone(),
                after,
                limit: None,
            });
        }
        BoardRead::Threads(BoardThreadsParams {
            parent_id: self.parent.as_ref().expect("board parent is set").clone(),
            after,
            limit: None,
        })
    }

    fn thread_request(
        &self,
        thread_id: demi_protocol::board::ThreadId,
        after: Option<String>,
    ) -> BoardRead {
        if let Some(repo_id) = &self.repo {
            return BoardRead::RepoThread(RepoThreadParams {
                repo_id: repo_id.clone(),
                thread_id,
                after,
                limit: None,
            });
        }
        BoardRead::Thread(BoardThreadParams {
            parent_id: self.parent.as_ref().expect("board parent is set").clone(),
            thread_id,
            after,
            limit: None,
        })
    }

    pub(super) fn open(&mut self, parent: AgentId, parent_name: String) {
        self.parent = Some(parent);
        self.repo = None;
        self.parent_name = parent_name;
        self.open_threads();
    }

    pub(super) fn open_repos(&mut self) {
        self.parent = None;
        self.repo = None;
        self.screen = Screen::Repos;
        self.repos.clear();
        self.confirmed_page = false;
        self.detail = None;
        self.list_view = BoardViewport::default();
        self.start(BoardRead::Repos);
    }

    fn open_threads(&mut self) {
        self.screen = Screen::Threads;
        self.list.clear();
        self.list_next = None;
        self.list_view = BoardViewport::default();
        self.confirmed_page = false;
        self.detail = None;
        self.error = None;
        let request = self.threads_request(None);
        self.start(request);
    }

    fn open_detail(&mut self, thread_id: ThreadId) {
        self.screen = Screen::Thread;
        self.confirmed_page = false;
        self.detail = Some(ThreadDetail::default());
        let request = self.thread_request(thread_id, None);
        self.start(request);
    }

    pub(super) fn close(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.screen = Screen::Closed;
        self.request = None;
        self.query_due = false;
        self.loading = false;
        self.error = None;
        self.detail = None;
    }

    pub(super) fn refresh(&mut self) {
        if !self.is_open() {
            return;
        }
        self.error = None;
        match self.screen {
            Screen::Repos => self.open_repos(),
            Screen::Threads => self.open_threads(),
            Screen::Thread => {
                let thread_id = self
                    .detail
                    .as_ref()
                    .and_then(|detail| detail.summary.as_ref())
                    .map(|summary| summary.thread_id.clone())
                    .or_else(|| self.request.as_ref().and_then(thread_id_from_request));
                let Some(thread_id) = thread_id else {
                    return;
                };
                self.open_detail(thread_id);
            }
            Screen::Closed => {}
        }
    }

    pub(super) fn back(&mut self) -> bool {
        match self.screen {
            Screen::Thread => {
                // Cancel the detail request, revealing the already-loaded list.
                self.close();
                self.screen = Screen::Threads;
                true
            }
            Screen::Threads if self.repo.is_some() => {
                self.open_repos();
                true
            }
            Screen::Threads | Screen::Repos => {
                self.close();
                true
            }
            Screen::Closed => false,
        }
    }

    fn viewport(&mut self) -> &mut BoardViewport {
        self.detail
            .as_mut()
            .map_or(&mut self.list_view, |detail| &mut detail.viewport)
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        let count = match self.screen {
            Screen::Repos => self.repos.len(),
            Screen::Threads => self.list.len() + usize::from(self.list_next.is_some()),
            Screen::Thread => self.detail.as_ref().map_or(0, ThreadDetail::item_count),
            Screen::Closed => return,
        };
        let view = self.viewport();
        view.browsing = false;
        view.selected = view
            .selected
            .saturating_add_signed(delta)
            .min(count.saturating_sub(1));
    }

    pub(super) fn open_selected(&mut self) {
        if self.loading || self.query_due {
            return;
        }
        let view = self.viewport();
        if view.wheel_unpainted {
            return;
        }
        if view.browsing && view.selection_hidden {
            view.browsing = false;
            return;
        }
        match self.screen {
            Screen::Repos => {
                if let Some(repo) = self.repos.get(self.list_view.selected) {
                    self.repo = Some(repo.repo_id.clone());
                    self.parent_name = repo.repo_root.clone();
                    self.open_threads();
                }
            }
            Screen::Threads => {
                if self.list_view.selected == self.list.len() && self.list_next.is_some() {
                    self.more();
                    return;
                }
                let Some(summary) = self.list.get(self.list_view.selected) else {
                    return;
                };
                self.open_detail(summary.thread_id.clone());
            }
            Screen::Thread => {
                let Some(detail) = self.detail.as_ref() else {
                    return;
                };
                let more_index = usize::from(detail.root.is_some()) + detail.replies.len();
                if detail.next.is_some() && detail.viewport.selected == more_index {
                    self.more();
                }
            }
            Screen::Closed => {}
        }
    }

    pub(super) fn more(&mut self) {
        match self.screen {
            Screen::Threads => {
                let Some(after) = self.list_next.clone() else {
                    return;
                };
                let selected = self.list.len();
                let request = self.threads_request(Some(after));
                self.start(request);
                self.list_view.selected = selected;
            }
            Screen::Thread => {
                let Some(detail) = self.detail.as_ref() else {
                    return;
                };
                let (Some(after), Some(summary)) = (detail.next.clone(), detail.summary.as_ref())
                else {
                    return;
                };
                let selected = usize::from(detail.root.is_some()) + detail.replies.len();
                let thread_id = summary.thread_id.clone();
                let request = self.thread_request(thread_id, Some(after));
                self.start(request);
                if let Some(detail) = self.detail.as_mut() {
                    detail.viewport.selected = selected;
                }
            }
            Screen::Repos | Screen::Closed => {}
        }
    }

    pub(super) fn complete(
        &mut self,
        generation: u64,
        request: BoardRead,
        result: Result<BoardReadResult, String>,
    ) {
        if generation != self.generation || self.request.as_ref() != Some(&request) {
            return;
        }
        self.query_due = false;
        self.loading = false;
        if !response_matches_scope(&request, &result) {
            self.error = Some("Board response did not match the requested scope".into());
            return;
        }
        match result {
            Err(error) => self.error = Some(error),
            Ok(BoardReadResult::Threads(page))
                if matches!(&request, BoardRead::Threads(_)) && self.screen == Screen::Threads =>
            {
                self.accept_threads(
                    request,
                    BoardPage {
                        items: page
                            .items
                            .into_iter()
                            .map(|thread| thread.summary)
                            .collect(),
                        next: page.next,
                    },
                );
                self.error = None;
            }
            Ok(BoardReadResult::Thread(page))
                if matches!(&request, BoardRead::Thread(_)) && self.screen == Screen::Thread =>
            {
                let BoardThreadPage {
                    thread,
                    root,
                    replies,
                } = *page;
                self.accept_thread(
                    request,
                    BoardThreadPage {
                        thread: thread.summary,
                        root,
                        replies,
                    },
                );
                self.error = None;
            }
            Ok(BoardReadResult::Repos(repos)) if self.screen == Screen::Repos => {
                self.repos = repos;
                self.confirmed_page = true;
            }
            Ok(BoardReadResult::RepoThreads(page))
                if self.screen == Screen::Threads
                    && matches!(request, BoardRead::RepoThreads(_)) =>
            {
                self.accept_threads(request, page)
            }
            Ok(BoardReadResult::RepoThread(page))
                if self.screen == Screen::Thread && matches!(request, BoardRead::RepoThread(_)) =>
            {
                self.accept_thread(request, *page)
            }
            Ok(_) => self.error = Some("Board response did not match the requested view".into()),
        }
    }

    fn accept_threads(&mut self, request: BoardRead, page: BoardPage<RepoThreadSummary>) {
        let append = match request {
            BoardRead::Threads(params) => params.after.is_some(),
            BoardRead::RepoThreads(params) => params.after.is_some(),
            _ => false,
        };
        if append {
            self.list.extend(page.items);
        } else {
            self.list = page.items;
        }
        self.list_next = page.next;
        self.confirmed_page = true;
        if self.list.is_empty() {
            self.list_view.selected = 0;
        } else {
            self.list_view.selected = self
                .list_view
                .selected
                .min(self.list.len().saturating_sub(1) + usize::from(self.list_next.is_some()));
        }
    }

    fn accept_thread(&mut self, request: BoardRead, page: BoardThreadPage<RepoThreadSummary>) {
        let append = match request {
            BoardRead::Thread(params) => params.after.is_some(),
            BoardRead::RepoThread(params) => params.after.is_some(),
            _ => false,
        };
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        if append {
            detail.replies.extend(page.replies.items);
        } else {
            detail.replies = page.replies.items;
        }
        detail.summary = Some(page.thread);
        detail.root = Some(page.root);
        detail.next = page.replies.next;
        self.confirmed_page = true;
        detail.viewport.selected = detail
            .viewport
            .selected
            .min(detail.item_count().saturating_sub(1));
    }

    pub(super) fn title(&self) -> String {
        match (self.screen, self.repo.is_some()) {
            (Screen::Repos, _) => "Repository boards · pull-only".into(),
            (_, true) => "Repository board · pull-only".into(),
            _ => "Agent board · pull-only".into(),
        }
    }

    pub(super) fn parent(&self) -> Option<&AgentId> {
        self.parent.as_ref()
    }

    pub(super) fn is_detail(&self) -> bool {
        self.screen == Screen::Thread
    }

    pub(super) fn wheel(&mut self, delta: isize) {
        if self.is_detail() {
            self.scroll(delta);
        } else {
            let previous = self.list_view.selected;
            self.move_selection(delta.signum());
            self.list_view.wheel_unpainted |= self.list_view.selected != previous;
        }
    }

    pub(super) fn scroll(&mut self, delta: isize) {
        let view = self.viewport();
        view.browsing = true;
        view.scroll = view.scroll.saturating_add_signed(delta);
    }

    fn has_thread_data(&self) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|detail| detail.root.is_some() || !detail.replies.is_empty())
    }

    fn has_page_data(&self) -> bool {
        self.confirmed_page
    }

    fn scope_lines(
        &self,
        width: usize,
        agent_label: impl Fn(&AgentId, usize) -> String,
    ) -> Vec<Line<'static>> {
        if self.screen == Screen::Repos {
            return vec![Line::styled(
                "Scope: repository boards available to this owner",
                super::theme::MUTED,
            )];
        }
        if let Some(repo_id) = &self.repo {
            let path = demi_render::wrap::wrap_line_indent(
                Line::from(format!("Repository: {}", safe_inline(&self.parent_name))),
                width.max(1),
                None,
            );
            return path
                .into_iter()
                .map(|line| line.style(super::theme::MUTED))
                .chain(std::iter::once(Line::styled(
                    format!("Repo ID: {}", safe_inline(&repo_id.0)),
                    super::theme::MUTED,
                )))
                .collect();
        }
        self.parent.as_ref().map_or_else(
            || vec![Line::styled("Scope: unavailable", super::theme::MUTED)],
            |parent| {
                let name_width =
                    width.saturating_sub("Parent: ".len() + " · parent + children".len());
                let label = agent_label(parent, name_width);
                vec![
                    Line::styled(
                        format!("Parent: {label} · parent + children"),
                        super::theme::MUTED,
                    ),
                    Line::styled(
                        format!("Parent ID: {}", safe_inline(&parent.0)),
                        super::theme::MUTED,
                    ),
                ]
            },
        )
    }

    fn error_label(&self, error: &str) -> String {
        if error.contains("Boards unavailable") || error.contains("method not found") {
            "Boards unavailable".into()
        } else {
            format!("Read failed: {}", safe_inline(error))
        }
    }
}

impl ThreadDetail {
    fn item_count(&self) -> usize {
        usize::from(self.root.is_some()) + self.replies.len() + usize::from(self.next.is_some())
    }
}

fn thread_id_from_request(request: &BoardRead) -> Option<demi_protocol::board::ThreadId> {
    match request {
        BoardRead::Thread(params) => Some(params.thread_id.clone()),
        BoardRead::RepoThread(params) => Some(params.thread_id.clone()),
        _ => None,
    }
}

fn response_matches_scope(request: &BoardRead, result: &Result<BoardReadResult, String>) -> bool {
    let Ok(result) = result else {
        return true;
    };
    match (request, result) {
        (BoardRead::Repos, BoardReadResult::Repos(_)) => true,
        (BoardRead::Threads(params), BoardReadResult::Threads(page)) => page
            .items
            .iter()
            .all(|thread| thread.parent_id == params.parent_id),
        (BoardRead::Thread(params), BoardReadResult::Thread(page)) => {
            page.thread.parent_id == params.parent_id
                && page.thread.summary.thread_id == params.thread_id
        }
        (BoardRead::RepoThreads(_), BoardReadResult::RepoThreads(_)) => true,
        (BoardRead::RepoThread(params), BoardReadResult::RepoThread(page)) => {
            page.thread.thread_id == params.thread_id
        }
        _ => false,
    }
}

impl App {
    /// Open the exact parent selected by Project Desk; this does not depend on
    /// the current chat recipient, which can remain General.
    pub(super) fn open_project_board(&mut self, parent: &AgentId) -> bool {
        let before = self.leader_anchor();
        if !self.drain_feed() || self.leader_anchor() != before {
            self.notice(
                Severity::Warning,
                "Board scope is not current; select it again",
            );
            return false;
        }
        let forest = row_forest(&self.agents);
        let Some(index) = forest.lookup(parent).unique() else {
            self.notice(
                Severity::Warning,
                "The exact board parent is no longer uniquely registered",
            );
            return false;
        };
        let name = self.agents[index].name.clone();
        self.open_board_scope(parent.clone(), name);
        true
    }

    /// Repository boards are a daemon-authorized owner catalog, not a board
    /// inferred from the current chat or project name.
    pub(super) fn open_repo_boards(&mut self) {
        self.transcript_drag = None;
        self.board.open_repos();
        self.dismiss_pickers();
        self.focus = super::Focus::Board;
        self.dirty = true;
    }

    fn open_board_scope(&mut self, parent: AgentId, name: String) {
        self.transcript_drag = None;
        self.board.open(parent, name);
        self.dismiss_pickers();
        self.focus = super::Focus::Board;
        self.dirty = true;
    }

    pub(super) fn draw_board(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) -> Rect {
        self.hit_rects.board_rect = area;
        self.hit_rects.board_content = Rect::default();
        self.hit_rects.input_rect = Rect::default();
        self.hit_rects.slash_popup = None;
        self.hit_rects.transcript_hidden = true;
        self.hit_rects.transcript_inner = Rect::default();
        if area.is_empty() {
            return Rect::default();
        }

        frame.render_widget(
            Paragraph::new(Line::styled(self.board.title(), super::theme::ACCENT)),
            Rect::new(area.x, area.y, area.width, 1),
        );
        if area.height < 2 {
            return Rect::default();
        }
        frame.render_widget(
            Paragraph::new(Line::styled(
                "─".repeat(usize::from(area.width)),
                super::theme::MUTED,
            )),
            Rect::new(area.x, area.y + 1, area.width, 1),
        );
        let mut content = Rect::new(
            area.x,
            area.y + 2,
            area.width,
            area.height.saturating_sub(2),
        );
        let mut feedback = PaneFeedback::collect(self, false, false);
        let local_status = if !self.link.connected {
            Some(Line::styled(
                if self.board.has_page_data() {
                    "Offline · showing the last confirmed board page"
                } else {
                    "Offline · no board page is available"
                },
                super::theme::MUTED,
            ))
        } else if let Some(error) = &self.board.error {
            Some(form_issue(Severity::Error, &self.board.error_label(error)))
        } else if self.board.loading {
            let label = match self.board.screen {
                Screen::Repos => "Loading repositories…",
                Screen::Threads if self.board.list.is_empty() => "Loading threads…",
                Screen::Thread if !self.board.has_thread_data() => "Loading thread…",
                _ => "Refreshing… (showing stale data)",
            };
            Some(Line::styled(label, super::theme::MUTED))
        } else {
            None
        };
        if let Some(line) = local_status {
            feedback.pane.insert(0, line);
        }
        let notice = feedback.draw_strip(frame, &mut content, 1);
        if content.is_empty() {
            return notice;
        }

        let footer_rows = usize::from(content.height > 1);
        let footer_y = content.bottom().saturating_sub(footer_rows as u16);
        let mut view_area = Rect::new(
            content.x,
            content.y,
            content.width,
            footer_y.saturating_sub(content.y),
        );
        let scope_lines = self
            .board
            .scope_lines(usize::from(content.width), |id, width| {
                self.agent_label(id, width)
            });
        if usize::from(view_area.height) > scope_lines.len() + 1 {
            for line in scope_lines {
                frame.render_widget(
                    Paragraph::new(line),
                    Rect::new(view_area.x, view_area.y, view_area.width, 1),
                );
                view_area.y = view_area.y.saturating_add(1);
                view_area.height = view_area.height.saturating_sub(1);
            }
        }
        self.hit_rects.board_content = view_area;

        let mut lines = Vec::new();
        let mut selected_line = 0;
        if self.board.screen == Screen::Repos {
            if self.board.repos.is_empty() {
                if !self.board.loading && self.board.error.is_none() {
                    lines.push(Line::styled(
                        "No repository boards are available.",
                        super::theme::MUTED,
                    ));
                }
            } else {
                for (index, repo) in self.board.repos.iter().enumerate() {
                    let selected = index == self.board.list_view.selected;
                    if selected {
                        selected_line = lines.len();
                    }
                    let style = if selected {
                        super::theme::HIGHLIGHT
                    } else {
                        Style::default()
                    };
                    lines.push(Line::from(safe_inline(&repo.repo_root)).style(style));
                    lines.push(
                        Line::from(format!("  Repo ID: {}", safe_inline(&repo.repo_id.0))).style(
                            if selected {
                                super::theme::HIGHLIGHT
                            } else {
                                super::theme::MUTED
                            },
                        ),
                    );
                }
            }
        } else if self.board.is_detail() {
            if let Some(detail) = self.board.detail.as_ref()
                && let (Some(summary), Some(root)) = (&detail.summary, &detail.root)
            {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("{} · ", topic_label(summary.topic)),
                        super::theme::ACCENT,
                    ),
                    Span::styled(safe_inline(&summary.title), super::theme::SELECTED),
                    Span::styled(
                        format!(
                            " · {} repl{}",
                            summary.reply_count,
                            if summary.reply_count == 1 { "y" } else { "ies" }
                        ),
                        super::theme::MUTED,
                    ),
                ]));
                lines.push(super::surface::field("Thread ID", &summary.thread_id.0));
                lines.push(Line::from(""));
                for (i, post) in std::iter::once(root).chain(&detail.replies).enumerate() {
                    let label = if i == 0 { "Root" } else { "Reply" };
                    let selected = detail.viewport.selected == i;
                    if selected {
                        selected_line = lines.len();
                    }
                    lines.extend(post_header_lines(
                        label,
                        post,
                        usize::from(view_area.width),
                        selected,
                        |id, width| self.agent_label(id, width),
                    ));
                    lines.extend(body_lines(&post.body));
                    lines.extend(mention_lines(post));
                    lines.push(Line::from(""));
                }
                if detail.next.is_some() {
                    push_more(
                        &mut lines,
                        &mut selected_line,
                        detail.viewport.selected == 1 + detail.replies.len(),
                    );
                }
            }
        } else {
            for (index, thread) in self.board.list.iter().enumerate() {
                if index == self.board.list_view.selected {
                    selected_line = lines.len();
                }
                let topic = topic_label(thread.topic);
                let line = Line::from(vec![
                    Span::styled(format!("{topic:<9} "), super::theme::ACCENT),
                    Span::styled(safe_inline(&thread.title), Style::default()),
                    Span::styled(
                        format!(
                            "  · {} repl{}",
                            thread.reply_count,
                            if thread.reply_count == 1 { "y" } else { "ies" }
                        ),
                        super::theme::MUTED,
                    ),
                ]);
                lines.push(if index == self.board.list_view.selected {
                    line.style(super::theme::HIGHLIGHT)
                } else {
                    line
                });
            }
            if self.board.list_next.is_some() {
                push_more(
                    &mut lines,
                    &mut selected_line,
                    self.board.list_view.selected == self.board.list.len(),
                );
            }
            if self.board.list.is_empty() && !self.board.loading && self.board.error.is_none() {
                lines.push(Line::styled(
                    if self.board.repo.is_some() {
                        "No threads in this repository board."
                    } else {
                        "No threads in this agent board."
                    },
                    super::theme::MUTED,
                ));
            }
        }

        let (lines, selected_line) =
            wrap_board_lines(lines, usize::from(view_area.width).max(1), selected_line);
        let view = self.board.viewport();
        let available = usize::from(view_area.height);
        if available > 0 && !view.browsing {
            scroll_into_view(&mut view.scroll, selected_line, available);
        }
        view.scroll = view
            .scroll
            .min(lines.len().saturating_sub(usize::from(view_area.height)));
        view.selection_hidden = !(view.scroll..view.scroll + available).contains(&selected_line);
        view.wheel_unpainted &= view.selection_hidden;
        let viewport = lines
            .into_iter()
            .skip(view.scroll)
            .take(usize::from(view_area.height))
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(viewport), view_area);

        if footer_rows > 0 {
            let hint = board_hint(&self.board, usize::from(content.width));
            frame.render_widget(
                Paragraph::new(Line::styled(hint, super::theme::MUTED)),
                Rect::new(content.x, content.bottom() - 1, content.width, 1),
            );
        }
        notice
    }
}

fn wrap_board_lines(
    lines: Vec<Line<'static>>,
    width: usize,
    selected_line: usize,
) -> (Vec<Line<'static>>, usize) {
    let mut wrapped = Vec::new();
    let mut selected_row = 0;
    for (index, line) in lines.into_iter().enumerate() {
        if index == selected_line {
            selected_row = wrapped.len();
        }
        let mut rows = demi_render::wrap::wrap_line_indent(line, width.max(1), None);
        if rows.is_empty() {
            rows.push(Line::default());
        }
        wrapped.extend(rows);
    }
    (wrapped, selected_row)
}

fn push_more(lines: &mut Vec<Line<'static>>, selected_line: &mut usize, selected: bool) {
    let style = if selected {
        *selected_line = lines.len();
        super::theme::HIGHLIGHT
    } else {
        super::theme::MUTED
    };
    lines.push(Line::from("More…  (Enter)").style(style));
}

fn topic_label(topic: BoardTopic) -> &'static str {
    match topic {
        BoardTopic::Contract => "Contract",
        BoardTopic::Question => "Question",
        BoardTopic::Handoff => "Handoff",
    }
}

fn post_header_lines(
    label: &str,
    post: &BoardPost,
    width: usize,
    selected: bool,
    agent_label: impl Fn(&AgentId, usize) -> String,
) -> Vec<Line<'static>> {
    let name_budget = width.saturating_sub(label.len() + 3);
    let author = agent_label(&post.author.id, name_budget);
    let style = if selected {
        super::theme::HIGHLIGHT
    } else {
        Style::default()
    };
    vec![
        Line::from(format!("{label} · {author}")).style(style),
        Line::styled(
            format!("Author: {}", safe_inline(&post.author.id.0)),
            super::theme::MUTED,
        ),
        Line::styled(
            format!("Post ID: {}", safe_inline(&post.post_id.0)),
            super::theme::MUTED,
        ),
        Line::styled(
            format!("Created: {} ms since Unix epoch", post.created_at.0),
            super::theme::MUTED,
        ),
    ]
}

fn board_hint(board: &BoardState, width: usize) -> &'static str {
    if width < 40 {
        return if board.is_detail() {
            if board
                .detail
                .as_ref()
                .is_some_and(|detail| detail.next.is_some())
            {
                "↵ More · Esc"
            } else {
                "Esc threads"
            }
        } else {
            "↵ open · Esc"
        };
    }
    if width >= 54 {
        return match board.screen {
            Screen::Repos => "↑/↓ select · Enter repo · ^R refresh · Esc chat",
            Screen::Thread
                if board
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.next.is_some()) =>
            {
                "↑/↓ move · Enter More · ^R refresh · Esc threads"
            }
            Screen::Thread => "↑/↓ move · ^R refresh · Esc threads",
            Screen::Threads if board.repo.is_some() => {
                "↑/↓ select · Enter thread · ^R refresh · Esc repos"
            }
            _ => "↑/↓ select · Enter thread · ^R refresh · Esc chat",
        };
    }
    match board.screen {
        Screen::Repos => "↑↓ move ↵ repo ^R refresh Esc chat",
        Screen::Thread
            if board
                .detail
                .as_ref()
                .is_some_and(|detail| detail.next.is_some()) =>
        {
            "↑↓ move ↵ More ^R refresh Esc threads"
        }
        Screen::Thread => "↑↓ move ^R refresh Esc threads",
        Screen::Threads if board.repo.is_some() => "↑↓ move ↵ open ^R refresh Esc repos",
        _ => "↑↓ move ↵ open ^R refresh Esc chat",
    }
}

fn mention_lines(post: &BoardPost) -> Vec<Line<'static>> {
    if post.mentions.is_empty() {
        return Vec::new();
    }
    let mentions = post
        .mentions
        .iter()
        .map(|mention| {
            format!(
                "{} ({})",
                safe_inline(&mention.name),
                safe_inline(&mention.id.0)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    vec![Line::from(vec![
        Span::styled("Mentions: ", super::theme::MUTED),
        Span::raw(mentions),
    ])]
}

fn body_lines(body: &str) -> Vec<Line<'static>> {
    body.split('\n')
        .map(|line| Line::from(safe_body_line(line)))
        .collect()
}

pub(super) use crate::literal::safe_inline;

fn safe_body_line(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '\t' => out.push_str("    "),
            ch if crate::literal::inline_control(ch) => {
                out.push_str(&format!("\\u{{{:04x}}}", ch as u32));
            }
            ch => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::row;
    use demi_protocol::board::{
        BoardAgent, BoardPost, BoardThreadPage, BoardThreadSummary, BoardTopic,
    };
    use demi_protocol::board::{PostId, ThreadId};
    use demi_protocol::ids::Timestamp;

    fn sample_thread(parent: &AgentId, thread: &str) -> BoardThreadSummary {
        BoardThreadSummary {
            parent_id: parent.clone(),
            summary: RepoThreadSummary {
                thread_id: ThreadId::from(thread),
                topic: BoardTopic::Contract,
                title: "Safe title".into(),
                created_at: Timestamp(1),
                updated_at: Timestamp(2),
                reply_count: 1,
            },
        }
    }

    fn post(id: &str, body: &str, name: &str) -> BoardPost {
        BoardPost {
            post_id: PostId::from(id),
            author: BoardAgent {
                id: AgentId::from("01ABCDEF0123456789ABCDEF01"),
                name: name.into(),
            },
            body: body.into(),
            mentions: vec![],
            created_at: Timestamp(1),
        }
    }

    #[test]
    fn ignores_a_late_result_after_switching_parent_or_closing() {
        let mut board = BoardState::default();
        let first = AgentId::from("parent-a");
        board.open(first.clone(), "A".into());
        let (old_generation, old_request) = board.take_due().unwrap();
        board.open(AgentId::from("parent-b"), "B".into());
        let page = BoardPage {
            items: vec![sample_thread(&first, "thread-a")],
            next: None,
        };
        board.complete(
            old_generation,
            old_request,
            Ok(BoardReadResult::Threads(page)),
        );
        assert!(board.list.is_empty());
        board.close();
        assert!(!board.is_open());
    }

    #[test]
    fn paging_appends_in_order_and_refresh_starts_from_page_one() {
        let parent = AgentId::from("parent-a");
        let mut board = BoardState::default();
        board.open(parent.clone(), "Lead".into());
        let (generation, request) = board.take_due().unwrap();
        board.complete(
            generation,
            request,
            Ok(BoardReadResult::Threads(BoardPage {
                items: vec![sample_thread(&parent, "t1")],
                next: Some("cursor".into()),
            })),
        );
        board.list_view.selected = 1;
        board.open_selected();
        let (generation, request) = board.take_due().unwrap();
        assert!(
            matches!(request, BoardRead::Threads(ref params) if params.after.as_deref() == Some("cursor"))
        );
        board.complete(
            generation,
            request,
            Ok(BoardReadResult::Threads(BoardPage {
                items: vec![sample_thread(&parent, "t2")],
                next: None,
            })),
        );
        assert_eq!(
            board
                .list
                .iter()
                .map(|t| t.thread_id.0.as_str())
                .collect::<Vec<_>>(),
            ["t1", "t2"]
        );
        board.list_view.selected = 0;
        board.open_selected();
        let (_, request) = board.take_due().unwrap();
        assert!(matches!(request, BoardRead::Thread(_)));
        board.refresh(); // The initial detail reply hasn't arrived; keep its thread ID.
        assert_eq!(board.take_due().unwrap().1, request);
        board.back();
        assert!(board.take_due().is_none());
        assert_eq!(board.list.len(), 2);
        board.refresh();
        let (_, request) = board.take_due().unwrap();
        assert!(matches!(request, BoardRead::Threads(ref params) if params.after.is_none()));
    }

    #[test]
    fn board_list_wheel_steps_one_thread_and_pans_without_opening() {
        use crossterm::event::MouseEventKind;
        use ratatui::{Terminal, backend::TestBackend};
        let mut app = App::default();
        let parent = AgentId::from("parent-a");
        app.board.open(parent.clone(), "Lead".into());
        let (generation, request) = app.board.take_due().unwrap();
        app.board.complete(
            generation,
            request,
            Ok(BoardReadResult::Threads(BoardPage {
                items: (0..24)
                    .map(|i| sample_thread(&parent, &format!("thread-{i:02}")))
                    .collect(),
                next: None,
            })),
        );
        app.focus = super::super::Focus::Board;
        let mut terminal = Terminal::new(TestBackend::new(36, 15)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let list = app.hit_rects.board_content;
        assert!(!list.is_empty());
        app.mouse(MouseEventKind::ScrollDown, list.x, list.y - 1);
        assert_eq!(
            app.board.list_view.selected, 0,
            "feedback is not a list hit"
        );
        for next in 1..=16 {
            app.mouse(MouseEventKind::ScrollDown, list.x, list.y);
            assert_eq!(app.board.list_view.selected, next);
            assert!(
                app.board.take_due().is_none(),
                "wheel must not fetch detail"
            );
            app.board.open_selected();
            assert!(app.board.take_due().is_none(), "unpainted row cannot open");
            terminal.draw(|frame| app.draw(frame)).unwrap();
            assert!(!app.board.list_view.selection_hidden);
        }
        assert!(app.board.list_view.scroll > 0);
        app.board.open_selected();
        let (_, request) = app.board.take_due().expect("open exact highlighted thread");
        assert!(matches!(request, BoardRead::Thread(params) if params.thread_id.0 == "thread-16"));
    }

    #[test]
    fn wrapped_board_rows_stay_within_width_and_keep_selected_physical_row() {
        let lines = vec![
            Line::from("short"),
            Line::from("a long unbroken title that must wrap across physical rows"),
        ];
        let (rows, selected) = wrap_board_lines(lines, 12, 1);
        assert!(rows.iter().all(|line| line.width() <= 12));
        assert_eq!(selected, 1);
        assert!(rows.len() > 2);
        for (mut scroll, selected, expected) in [(0, 1, 0), (0, 4, 3), (4, 1, 1)] {
            scroll_into_view(&mut scroll, selected, 2);
            assert_eq!(scroll, expected);
        }
    }

    #[test]
    fn displayed_untrusted_text_cannot_emit_terminal_controls_or_bidi_overrides() {
        assert_eq!(
            safe_inline("x\u{1b}[31m\u{202e}name"),
            "x\\u{001b}[31m\\u{202e}name"
        );
        assert_eq!(safe_body_line("a\tb\u{1b}"), "a    b\\u{001b}");
    }

    #[test]
    fn detail_response_pins_root_and_keeps_reply_pages_separate() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};

        let parent = AgentId::from("parent-a");
        let mut board = BoardState::default();
        board.open(parent.clone(), "Lead".into());
        let (generation, request) = board.take_due().unwrap();
        board.complete(
            generation,
            request,
            Ok(BoardReadResult::Threads(BoardPage {
                items: vec![sample_thread(&parent, "t1")],
                next: None,
            })),
        );
        board.open_selected();
        let (generation, request) = board.take_due().unwrap();
        let page = BoardThreadPage {
            thread: sample_thread(&parent, "t1"),
            root: post("root", &"wrapped root content ".repeat(40), "root-author"),
            replies: BoardPage {
                items: vec![post("reply", "reply body", "reply-author")],
                next: Some("reply-next".into()),
            },
        };
        board.complete(
            generation,
            request,
            Ok(BoardReadResult::Thread(Box::new(page))),
        );
        let detail = board.detail.as_ref().unwrap();
        assert_eq!(detail.root.as_ref().unwrap().post_id.0, "root");
        assert_eq!(detail.replies.len(), 1);
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let mut app = App {
            board,
            focus: super::super::Focus::Board,
            ..Default::default()
        };
        for (width, height) in [(54, 28), (40, 22), (40, 40), (80, 24), (120, 24)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let buffer = terminal.backend().buffer();
            let thread_row = (0..buffer.area.height)
                .find(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, *y)].symbol())
                        .collect::<String>()
                        .starts_with("Thread ID:")
                })
                .unwrap_or_else(|| panic!("{width}x{height}: thread ID field is painted"));
            assert_eq!(
                buffer[(0, thread_row)].fg,
                super::super::theme::ACCENT_COLOR,
                "{width}x{height}"
            );
            assert!(
                buffer[(0, thread_row)]
                    .modifier
                    .contains(ratatui::style::Modifier::BOLD),
                "{width}x{height}"
            );
        }

        app.key(key(KeyCode::Down)); // Reply
        app.key(key(KeyCode::Down)); // More…
        let mut terminal = Terminal::new(TestBackend::new(36, 9)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let content = app.hit_rects.board_content;
        let more_painted = |t: &Terminal<TestBackend>| {
            let buf = t.backend().buffer();
            (content.y..content.bottom()).any(|y| {
                buf[(content.x, y)]
                    .modifier
                    .contains(ratatui::style::Modifier::REVERSED)
                    && (content.x..content.right())
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                        .starts_with("More…")
            })
        };
        assert!(more_painted(&terminal));
        for _ in 0..4 {
            app.mouse(MouseEventKind::ScrollUp, content.x, content.y);
        }
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert!(!more_painted(&terminal));
        app.key(key(KeyCode::Enter));
        assert!(
            app.board.take_due().is_none(),
            "first Enter must reveal the offscreen More row"
        );
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert!(more_painted(&terminal));
        app.key(key(KeyCode::Enter));
        let (_, request) = app.board.take_due().unwrap();
        assert!(
            matches!(request, BoardRead::Thread(params) if params.after.as_deref() == Some("reply-next"))
        );
        app.key(key(KeyCode::Esc));
        assert!(app.board.screen == Screen::Threads && app.focus == super::super::Focus::Board);
        assert_eq!(app.board.list_view.selected, 0);
    }

    #[test]
    fn project_board_and_repository_catalog_hooks_keep_exact_scopes() {
        let mut app = App {
            agents: vec![row("general"), row("lead")],
            selected: Some("general".into()),
            ..Default::default()
        };
        assert!(app.open_project_board(&AgentId::from("lead")));
        assert_eq!(app.board.parent(), Some(&AgentId::from("lead")));
        assert!(matches!(
            app.board.take_due().unwrap().1,
            BoardRead::Threads(params) if params.parent_id == AgentId::from("lead")
        ));

        app.open_repo_boards();
        assert_eq!(app.focus, super::super::Focus::Board);
        assert!(matches!(app.board.take_due().unwrap().1, BoardRead::Repos));
    }

    #[test]
    fn mismatched_agent_scope_response_is_discarded() {
        let parent = AgentId::from("expected-parent");
        let mut board = BoardState::default();
        board.open(parent, "Lead".into());
        let (generation, request) = board.take_due().unwrap();
        board.complete(
            generation,
            request,
            Ok(BoardReadResult::Threads(BoardPage {
                items: vec![sample_thread(
                    &AgentId::from("other-parent"),
                    "wrong-thread",
                )],
                next: None,
            })),
        );
        assert!(board.list.is_empty());
        assert!(board.error.as_deref().unwrap().contains("requested scope"));
    }

    #[test]
    fn empty_board_states_are_semantically_muted() {
        use ratatui::{Terminal, backend::TestBackend, style::Modifier};

        let mut app = App::default();
        app.board.open(AgentId::from("lead"), "Lead".into());
        app.board.loading = false;
        app.board.confirmed_page = true;
        app.focus = super::super::Focus::Board;
        let mut terminal = Terminal::new(TestBackend::new(54, 28)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let empty_row = (0..buffer.area.height)
            .find(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, *y)].symbol())
                    .collect::<String>()
                    .starts_with("No threads in this agent board.")
            })
            .expect("empty state is painted");
        assert!(buffer[(0, empty_row)].modifier.contains(Modifier::DIM));
    }

    #[test]
    fn board_header_scope_and_footer_are_borderless_and_cell_bounded() {
        use ratatui::{Terminal, backend::TestBackend};
        use unicode_width::UnicodeWidthStr;

        let parent = AgentId::from("01ABCDEFGHJKMNPQRSTVWXYZ01");
        let mut app = App::default();
        app.board.open(
            parent.clone(),
            "A very long project lead name that must not replace the ID".into(),
        );
        app.focus = super::super::Focus::Board;
        let mut terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
        terminal
            .draw(|frame| {
                app.draw_board(frame, frame.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let display = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(display.contains("Agent board · pull-only"), "{display}");
        assert!(
            display.contains(&format!("Parent ID: {}", parent.0)),
            "{display}"
        );
        assert!(display.contains("Esc chat"), "{display}");
        assert!(
            !display.contains("╭") && !display.contains("┌"),
            "{display}"
        );
        for width in [40, 54, 80, 120] {
            let hint = board_hint(&app.board, width);
            assert!(UnicodeWidthStr::width(hint) <= width, "{width}: {hint}");
        }
    }
}
