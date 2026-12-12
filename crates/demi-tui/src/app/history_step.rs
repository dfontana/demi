//! A single backward block step may need several ordinary older pages.
//! Entry IDs are positional within this hydrate: prepending shifts them,
//! while rehydrating or visiting another chat invalidates the intent.
use demi_protocol::history::TranscriptPosition;
use demi_render::model::ItemId;
use ratatui::layout::Rect;

use super::App;

#[derive(PartialEq, Eq)]
pub(super) struct OlderStep {
    visit: u64,
    all_activity: bool,
    before: TranscriptPosition,
    area: Rect,
    focused: Option<ItemId>,
    anchor: Option<(ItemId, isize)>,
    scroll: usize,
}

impl App {
    pub(super) fn previous_block(&mut self) {
        self.check_older_step();
        if self.transcript.older_step.is_some() {
            return;
        }
        self.project_layout_only();
        let inner = self.hit_rects.transcript_inner;
        if self.hit_rects.transcript_hidden || inner.is_empty() {
            return;
        }
        let view = &mut self.transcript.view;
        if view.focus_step(false, usize::from(inner.height)) {
            self.transcript.restore_follow_bottom = Some(false);
        } else if self.can_page_previous_block() {
            self.transcript.older_step = self.older_step_anchor();
        }
        self.dirty = true;
    }

    fn older_step_anchor(&self) -> Option<OlderStep> {
        let view = &self.transcript.view;
        Some(OlderStep {
            visit: self.chat.visit,
            all_activity: self.chat_all_activity(),
            before: self.transcript.older?,
            area: self.hit_rects.transcript_area,
            focused: view.focused,
            anchor: view.scroll_anchor().map(|anchor| anchor.parts()),
            scroll: view.scroll,
        })
    }

    fn can_page_previous_block(&self) -> bool {
        self.command_lane != super::sync::CommandLane::Closed
            && self.can_use_chat_controls()
            && !self.hit_rects.transcript_hidden
            && !self.hit_rects.transcript_area.is_empty()
            && self.transcript_drag.is_none()
            && !self.transcript.model_changed
            && !self.chat_layout_write_pending()
    }

    pub(super) fn check_older_step(&mut self) {
        if self.transcript.older_step.is_some()
            && (!self.can_page_previous_block()
                || self.transcript.older_step != self.older_step_anchor())
        {
            self.cancel_older_step();
        }
    }

    pub(super) fn cancel_older_step(&mut self) {
        self.dirty |= self.transcript.older_step.take().is_some();
    }

    /// Only look in this prepend. In particular, with no selected item,
    /// changing the viewport height must not pick a previously loaded row.
    pub(super) fn continue_older_step(&mut self, added: usize) {
        let height = usize::from(self.hit_rects.transcript_inner.height).max(1);
        if !self.transcript.view.focus_last_prepended(added, height) {
            self.transcript.older_step = self.older_step_anchor();
        }
    }
}
