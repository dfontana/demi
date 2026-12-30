//! Path search outlives a frame, not its input. Compare the whole address and
//! caret as well as the edit revision: moving the caret can change the query
//! without editing the chat, and the repository field is not the prompt.
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};

use demi_protocol::agent::Role;

use super::{App, AtState, InputOwner, drafts::DraftScope, is_slash_command_prefix};
use crate::files::{self, Anchor, AtToken, Page, SearchSpec};
use crate::worker::PathWorker;

#[derive(PartialEq, Eq)]
pub(super) struct PathRequest {
    scope: DraftScope,
    visit: u64,
    revision: u64,
    cursor: usize,
    token: AtToken,
    spec: SearchSpec,
}

#[derive(Default)]
pub(super) struct Paths {
    worker: Option<PathWorker>,
    request: Option<PathRequest>,
    pending: Option<Receiver<Result<Page, String>>>,
    result: Option<AtState>,
    pub(super) generation: u64,
}

pub(super) fn display(path: &str, page: &Page, width: usize) -> String {
    let clipped = super::inbox::compact_tail(path, width);
    if let Some(suffix) = clipped.strip_prefix('…')
        && let Some(other) = page
            .rows
            .iter()
            .filter(|e| e.path != path && e.path.ends_with(suffix))
            .max_by_key(|e| {
                e.path
                    .bytes()
                    .zip(path.bytes())
                    .take_while(|(a, b)| a == b)
                    .count()
            })
    {
        return super::chat_identity::distinguish(path, &other.path, width);
    }
    clipped
}

impl App {
    pub(super) fn at_query(&self) -> Option<PathRequest> {
        let editor = self.completion_editor()?;
        let address = self.completion_revision();
        if !editor.is_inserting() || self.popup.at_dismissed.as_ref() == Some(&address) {
            return None;
        }
        let (scope, revision) = address;
        let scope = scope?;
        let text = editor.text();
        let cursor = editor.cursor_offset();
        let directories_only = self.project_repository_field_active();
        let (cwd, anchor, visit) = match &scope {
            DraftScope::NewProject(_) => {
                if self.input_owner() != InputOwner::Desk
                    || (!directories_only && super::desk::project_draft_slash(&text).is_some())
                {
                    return None;
                }
                let (_, visit) = self.project_prompt_stash_scope()?;
                (self.popup.launch_dir.as_ref()?, Anchor::Absolute, visit)
            }
            DraftScope::Chat(selected) => {
                if !self.composer_owns_input() || is_slash_command_prefix(&text) {
                    return None;
                }
                // Recalled text must resend as-is until edited.
                if let Some((agent, pos)) = &self.history_pos
                    && agent == selected
                    && self.history.get(agent).and_then(|h| h.get(*pos)) == Some(&text)
                {
                    return None;
                }
                let agent = self.agents.iter().find(|a| &a.id == selected)?;
                // Repository selection is not a cwd change. Only General
                // anchors relative prompt references at the TUI launch.
                match self.popup.launch_dir.as_ref() {
                    Some(launch) if agent.role == Role::Director => {
                        (launch, Anchor::Launch, self.chat.visit)
                    }
                    _ => (&agent.cwd, Anchor::Relative, self.chat.visit),
                }
            }
        };
        let token = if directories_only {
            files::leading_at_token(&text, cursor)?
        } else {
            files::at_token(&text, cursor)?
        };
        let spec = SearchSpec {
            query: token.query.clone(),
            cwd: cwd.clone(),
            home: self.popup.home.clone(),
            anchor,
            directories_only,
        };
        Some(PathRequest {
            scope,
            revision,
            visit,
            cursor,
            token,
            spec,
        })
    }

    pub(super) fn reset_path_search(&mut self) {
        let paths = &mut self.popup.paths;
        if paths.request.take().is_some()
            && let Some(worker) = &paths.worker
        {
            worker.clear();
        }
        paths.pending = None;
        paths.result = None;
        if self.hit_rects.path_choice.is_some() {
            self.reset_popup_choice();
        }
    }

    pub(super) fn refresh_listings(&mut self) {
        let Some(request) = self.at_query() else {
            self.reset_path_search();
            return;
        };
        if self.popup.paths.request.as_ref() != Some(&request) {
            if let Some(previous) = &self.popup.paths.request
                && (previous.scope != request.scope
                    || previous.visit != request.visit
                    || previous.spec.directories_only != request.spec.directories_only)
            {
                self.reset_path_search();
            }
            self.reset_popup_choice();
            self.dirty = true;
            let paths = &mut self.popup.paths;
            paths.generation = paths.generation.wrapping_add(1);
            paths.pending = None;
            paths.result = None;
            if paths.worker.is_none() {
                match PathWorker::start() {
                    Ok(worker) => paths.worker = Some(worker),
                    Err(error) => paths.result = Some(AtState::Failed(error)),
                }
            }
            if let Some(worker) = &paths.worker {
                paths.pending = Some(worker.search(request.spec.clone()));
            }
            paths.request = Some(request);
        }
        let paths = &mut self.popup.paths;
        if let Some(rx) = &paths.pending {
            paths.result = Some(match rx.try_recv() {
                Ok(Ok(page)) => AtState::Ready(Arc::new(page)),
                Ok(Err(error)) => AtState::Failed(error),
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    paths.worker = None;
                    AtState::Failed("Path search stopped".into())
                }
            });
            paths.pending = None;
            self.dirty = true;
        }
    }

    pub(super) fn at_matches(&self) -> Option<(AtToken, AtState)> {
        let request = self.at_query()?;
        let paths = &self.popup.paths;
        let state = if paths.request.as_ref() == Some(&request) {
            paths.result.clone().unwrap_or(AtState::Loading)
        } else {
            AtState::Loading
        };
        Some((request.token, state))
    }

    pub(super) fn path_popup_painted(&self) -> bool {
        self.hit_rects.slash_popup.is_some()
            && self.hit_rects.path_choice.is_some_and(|(generation, _)| {
                generation == self.popup.paths.generation
                    && self.popup.paths.request.is_some()
                    && self.at_query() == self.popup.paths.request
            })
    }

    pub(super) fn path_choice_painted(&self) -> bool {
        self.path_popup_painted()
            && self
                .hit_rects
                .path_choice
                .is_some_and(|(_, index)| index == self.popup.slash_index)
    }

    #[cfg(test)]
    pub(super) fn seed_paths(&mut self, page: Page) {
        self.reset_path_search();
        self.popup.paths.request = Some(self.at_query().expect("open @ completion"));
        self.popup.paths.generation += 1;
        self.popup.paths.result = Some(AtState::Ready(Arc::new(page)));
    }
}
