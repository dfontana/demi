//! Owner-only terminal imports. Neither a URI nor an attachment label is
//! editor text. No terminal or cache event can invoke Send.
mod stage;

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use demi_protocol::agent::AgentRow;
use demi_protocol::attachment::{AttachmentDraft, AttachmentRef, MAX_FILES};
use demi_protocol::ids::AgentId;
use demi_render::theme;
use image::ImageFormat;
use ratatui::text::{Line, Span};

use super::attachments::AttachmentTarget;
use super::chat_identity::shorten_name;
use super::program_status::ImportUpdate;
use super::{App, Worker};
use crate::literal::safe_inline;
use crate::terminal::drop::{DropEvent, DropFile, DropSupport, Target, Transfer};
use unicode_width::UnicodeWidthStr;

// The same transfer machinery serves both destinations. Only Chat carries a
// writer; the project variant cannot accidentally be submitted to a director.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ImportTarget {
    Chat(AttachmentTarget),
    Project {
        draft: AttachmentDraft,
        visit: u64,
        attempt: u64,
    },
}

#[derive(PartialEq, Eq, Hash)]
enum ImportKey {
    Chat(AgentId),
    Project(String),
}

impl ImportTarget {
    fn key(&self) -> ImportKey {
        match self {
            Self::Chat(target) => ImportKey::Chat(target.draft.id.clone()),
            Self::Project { draft, .. } => ImportKey::Project(draft.draft_id.clone()),
        }
    }
}

#[derive(Default)]
pub(super) struct Imports {
    next: u64,
    binding: Option<ImportTarget>,
    transfer: Option<Transfer>,
    image: Option<(ImportTarget, ImageFormat, Vec<u8>)>,
    job: Option<stage::Job>,
    failures: HashMap<ImportKey, (String, Instant)>,
    previews: HashMap<ImportKey, (String, stage::Preview)>,
    progress: Option<u8>,
    bytes: usize,
    hovering: bool,
    send_blocked: bool,
    result: Option<ImportUpdate>,
}

impl Imports {
    pub(super) fn forget_project_preview(&mut self, draft: &AttachmentDraft) {
        self.previews
            .remove(&ImportKey::Project(draft.draft_id.clone()));
    }
}

impl App {
    fn import_target(&mut self) -> Option<ImportTarget> {
        if self.project_prompt_root().is_some() {
            self.project_import_target()
        } else if self.composer_chrome.recipient == self.selected {
            self.attachment_import_target().map(ImportTarget::Chat)
        } else {
            None
        }
    }

    fn import_count(&self, target: &ImportTarget) -> Option<usize> {
        match target {
            ImportTarget::Chat(chat) => self
                .attachment_target_is_current(chat)
                .then(|| self.current_attachment_refs().len()),
            ImportTarget::Project { .. } => self.project_import_count(target),
        }
    }

    fn append_import(&mut self, target: &ImportTarget, refs: Vec<AttachmentRef>) -> bool {
        match target {
            ImportTarget::Chat(chat) => self.append_attachment_refs(chat, refs),
            ImportTarget::Project { .. } => self.append_project_refs(target, refs),
        }
    }

    pub(super) fn import_status(&mut self) -> ImportUpdate {
        if let Some(result) = self.imports.result.take() {
            return result;
        }
        if let Some(job) = self.imports.job.as_ref().filter(|job| !job.canceled()) {
            return job.status();
        }
        if self.import_pending() {
            return ImportUpdate::Copying {
                copied_bytes: self.imports.bytes as u64,
                verified_total_bytes: None,
            };
        }
        ImportUpdate::Idle
    }

    pub(super) fn show_import_send_blocked(&mut self) {
        // Don't leave a stale "wait" notice after the copy finishes.
        self.imports.send_blocked = true;
        self.dirty = true;
    }

    pub(super) fn import_pending(&self) -> bool {
        self.imports.transfer.is_some()
            || self.imports.image.is_some()
            || self.imports.job.as_ref().is_some_and(|j| !j.canceled())
    }

    pub(super) fn image_target(&mut self) -> Option<ImportTarget> {
        if !self.drain_feed() || self.imports.job.is_some() || self.imports.transfer.is_some() {
            return None;
        }
        // Use the same painted binding as a drop, even on terminals that
        // support clipboard images but not drag-and-drop.
        self.imports
            .binding
            .as_ref()
            .filter(|target| self.import_count(target).is_some())
            .cloned()
    }

    pub(super) fn paste_image(
        &mut self,
        target: ImportTarget,
        format: ImageFormat,
        bytes: Vec<u8>,
        now: Instant,
    ) {
        if self.image_target().as_ref() == Some(&target) {
            self.imports.image = Some((target, format, bytes));
        } else if matches!(target, ImportTarget::Project { .. }) {
            self.image_failure(&target, "Paste canceled · draft changed", now);
        }
    }

    pub(super) fn image_failure(&mut self, target: &ImportTarget, message: &str, now: Instant) {
        // Project feedback travels with the file draft, even across a stash.
        // A clipboard read isn't a cache job or a dashboard work outcome.
        match target {
            ImportTarget::Project { .. } => self.failure_hint(target.key(), message, now),
            ImportTarget::Chat(_) => self.notice(super::message::Severity::Warning, message),
        }
    }

    // The rule belongs to the copy destination or the files a Send would
    // include. Keep previous Send checks and failed attempts in the pane,
    // not on top of that rule. Don't displace feedback in another draft.
    pub(super) fn route_import_feedback(&self, row: &AgentRow, feedback: &mut super::PaneFeedback) {
        if self.bound_topic().is_some() || self.editor_agent.as_ref() != Some(&row.id) {
            return;
        }
        let key = ImportKey::Chat(row.id.clone());
        let active = self
            .imports
            .binding
            .as_ref()
            .is_some_and(|b| b.key() == key)
            && (self.imports.hovering || self.import_pending());
        let files = !self.current_attachment_refs().is_empty();
        let failure = self.imports.failures.get(&key);
        if (active || files || failure.is_some())
            && let Some(line) = feedback.input.take()
        {
            feedback.pane.insert(0, line);
        }
        if active
            && files
            && let Some(line) = self.attachment_label(&key, self.current_attachment_refs())
        {
            feedback.pane.insert(0, line);
        } else if files && let Some((message, _)) = failure {
            feedback
                .pane
                .push(Line::styled(message.clone(), theme::ATTENTION));
        }
    }

    pub(super) fn import_label(&self, row: &AgentRow, width: usize) -> Option<Line<'static>> {
        if self.bound_topic().is_some() || self.editor_agent.as_ref() != Some(&row.id) {
            return None;
        }
        let key = ImportKey::Chat(row.id.clone());
        self.transfer_label(&key, &row.name, width)
            .or_else(|| self.attachment_label(&key, self.current_attachment_refs()))
            .or_else(|| self.failure_label(&key))
    }

    pub(super) fn project_import_label(
        &self,
        draft: &AttachmentDraft,
        width: usize,
    ) -> Option<Line<'static>> {
        let key = ImportKey::Project(draft.draft_id.clone());
        self.transfer_label(&key, "New project", width)
            .or_else(|| self.failure_label(&key))
    }

    pub(super) fn project_attachment_label(
        &self,
        draft: &AttachmentDraft,
        refs: &[AttachmentRef],
    ) -> Option<Line<'static>> {
        self.attachment_label(&ImportKey::Project(draft.draft_id.clone()), refs)
    }

    fn transfer_label(
        &self,
        key: &ImportKey,
        recipient: &str,
        width: usize,
    ) -> Option<Line<'static>> {
        let state = &self.imports;
        if state.binding.as_ref().is_some_and(|b| &b.key() == key) {
            if self.import_pending() {
                let progress = match state.progress {
                    Some(p) => format!(" · {p}%"),
                    None if state.bytes == 0 => String::new(),
                    None if state.bytes < 1024 => format!(" · {} B", state.bytes),
                    None => format!(" · {} KiB", state.bytes / 1024),
                };
                let blocked = if state.send_blocked {
                    " · not sent"
                } else {
                    ""
                };
                return Some(Line::styled(
                    format!("Copying files{progress}{blocked}"),
                    theme::RUNNING,
                ));
            }
            if state.hovering {
                let host = nix::unistd::gethostname()
                    .ok()
                    .and_then(|name| name.into_string().ok())
                    .map(|s| safe_inline(&s))
                    .unwrap_or_else(|| "this host".into());
                let recipient = safe_inline(recipient);
                let full = format!("Copy to {recipient}@{host} · names + contents");
                let message = if full.width() <= width {
                    full
                } else {
                    let suffix = if width >= 32 { " · names+bytes" } else { "" };
                    let room = width.saturating_sub("Copy to @".width() + suffix.width());
                    // Keep New project intact when a recognizable host
                    // prefix…suffix still fits beside it.
                    let name_room =
                        if matches!(key, ImportKey::Project(_)) && recipient.width() + 4 <= room {
                            recipient.width()
                        } else {
                            room.saturating_sub(host.width().min(room / 2))
                        };
                    let name = shorten_name(&recipient, name_room);
                    let host = shorten_name(&host, room.saturating_sub(name.width()));
                    format!("Copy to {name}@{host}{suffix}")
                };
                return Some(Line::styled(message, theme::ATTENTION));
            }
        }
        None
    }

    fn failure_label(&self, key: &ImportKey) -> Option<Line<'static>> {
        self.imports
            .failures
            .get(key)
            .map(|(message, _)| Line::styled(message.clone(), theme::ATTENTION))
    }

    fn attachment_label(&self, key: &ImportKey, refs: &[AttachmentRef]) -> Option<Line<'static>> {
        let last = refs.last()?;
        let noun = if refs.len() == 1 { "file" } else { "files" };
        let mut spans = vec![Span::styled(
            format!("{} {noun} · Alt+d remove · ", refs.len()),
            theme::OWNER,
        )];
        if let Some((id, preview)) = self.imports.previews.get(key)
            && id == &last.id
        {
            spans.extend(preview.pixels.clone());
            spans.push(Span::raw(format!(" {} ", preview.dimensions)));
        }
        spans.push(Span::raw(safe_inline(&last.name)));
        Some(Line::from(spans))
    }

    fn copy_failure(&mut self, id: ImportKey, reason: impl ToString, now: Instant) {
        self.imports.result = Some(ImportUpdate::Failed);
        self.failure_hint(id, reason, now);
    }

    fn failure_hint(&mut self, id: ImportKey, reason: impl ToString, now: Instant) {
        self.imports
            .failures
            .insert(id, (reason.to_string(), now + Duration::from_secs(6)));
        self.dirty = true;
    }

    pub(super) fn release_imports(&mut self) {
        if let Some(job) = &self.imports.job {
            job.cancel();
        }
        if let Some(draft) = self.imports.binding.take()
            && (self.imports.transfer.is_some() || self.imports.job.is_some())
        {
            self.copy_failure(draft.key(), "Copy canceled", Instant::now());
            self.imports.result = Some(ImportUpdate::Cancelled);
        }
        self.imports.transfer = None;
        self.imports.image = None;
        self.imports.hovering = false;
        self.imports.progress = None;
        self.imports.bytes = 0;
    }

    pub(super) fn tick_imports(
        &mut self,
        worker: &Worker,
        caught_up: bool,
        now: Instant,
    ) -> io::Result<()> {
        self.imports.failures.retain(|_, (_, end)| {
            self.dirty |= now >= *end;
            now < *end
        });
        let mut out = self.tty.output();
        let eligible = self.tty.direct()
            && caught_up
            && self.telemetry_current()
            && !self.hit_rects.input_rect.is_empty();
        let draft = eligible.then(|| self.import_target()).flatten();
        if draft != self.imports.binding {
            self.release_imports();
            self.imports.next = self.imports.next.wrapping_add(1);
            self.imports.binding = draft;
        }
        if let Some((target, format, bytes)) = self.imports.image.take()
            && self.imports.binding.as_ref() == Some(&target)
        {
            let name = if format == ImageFormat::Png {
                "paste.png"
            } else {
                "paste.jpg"
            };
            self.start_copy(
                worker,
                target,
                vec![DropFile {
                    name: name.into(),
                    bytes,
                }],
                Some(format),
                now,
            )?;
        }
        self.check_job(now)?;
        // Keep the painted binding for the pending paste, but retire the
        // OSC 72 arm while its disclosure row is occupied. Re-arm with a
        // fresh wire ID after the read (and any resulting copy) finishes.
        let target = (self.tty.drops.support() == DropSupport::Supported
            && !self.paste_pending()
            && self.hit_rects.input_rect.width >= 34 // compact names + bytes cue
            && self.imports.binding.is_some()
            && (self.imports.job.is_none() || self.imports.transfer.is_some()))
        .then_some(Target {
            binding: self.imports.next,
            rect: self.hit_rects.input_rect,
        });
        if let Some(event) = self.tty.drops.target(&mut out, target, now)? {
            self.drop_event(worker, event, now)?;
        }
        self.import_progress();
        out.flush()
    }

    pub(super) fn drop_frame(
        &mut self,
        worker: &Worker,
        body: &[u8],
        now: Instant,
    ) -> io::Result<()> {
        if body != b"72" && !body.starts_with(b"72;") {
            return Ok(());
        }
        let mut out = self.tty.output();
        // A terminal frame can arrive alongside a newer Row while read() was
        // blocked. Retire this transfer before asking for any more bytes.
        if self.imports.binding.is_some()
            && (!self.drain_feed()
                || self
                    .imports
                    .binding
                    .as_ref()
                    .is_some_and(|target| self.import_count(target).is_none()))
        {
            self.release_imports();
            self.tty.drops.target(&mut out, None, now)?;
        }
        if let Some(event) = self.tty.drops.on_osc(&mut out, body, now)? {
            self.drop_event(worker, event, now)?;
        }
        self.import_progress();
        out.flush()
    }

    fn import_progress(&mut self) {
        let hover = self.tty.drops.hovering();
        let bytes = self.tty.drops.progress().map_or(0, |(_, bytes)| bytes);
        let percent = self
            .imports
            .job
            .as_ref()
            .filter(|j| !j.canceled())
            .and_then(stage::Job::percent);
        self.dirty |= self.imports.hovering != hover
            || self.imports.progress != percent
            || (self.imports.bytes == 0) != (bytes == 0)
            || self.imports.bytes / 131072 != bytes / 131072;
        if !self.import_pending() {
            self.imports.send_blocked = false;
        }
        self.imports.hovering = hover;
        self.imports.progress = percent;
        self.imports.bytes = bytes;
    }

    fn drop_event(&mut self, worker: &Worker, event: DropEvent, now: Instant) -> io::Result<()> {
        let Some(target) = self.imports.binding.clone() else {
            return Ok(());
        };
        match event {
            DropEvent::Started(transfer) if transfer.binding() == self.imports.next => {
                self.imports.transfer = Some(transfer);
                self.imports.failures.remove(&target.key());
            }
            DropEvent::Failed { transfer, reason } if transfer.binding() == self.imports.next => {
                self.imports.transfer = None;
                if let Some(job) = &self.imports.job {
                    job.cancel();
                }
                self.copy_failure(target.key(), reason, now);
            }
            DropEvent::Remote { transfer, files } if Some(transfer) == self.imports.transfer => {
                self.start_copy(worker, target, files, None, now)?;
            }
            _ => return Ok(()),
        }
        self.dirty = true;
        Ok(())
    }

    fn start_copy(
        &mut self,
        worker: &Worker,
        target: ImportTarget,
        files: Vec<DropFile>,
        expected: Option<ImageFormat>,
        now: Instant,
    ) -> io::Result<()> {
        let deadline = self
            .imports
            .transfer
            .map_or(now + Duration::from_secs(30), Transfer::deadline);
        let started = match self.import_count(&target) {
            Some(n) if n + files.len() > MAX_FILES => Err("At most 8 files per draft"),
            Some(_) if self.imports.job.is_none() => stage::Job::start(
                worker.import_transport(),
                target.clone(),
                files,
                expected,
                deadline,
            ),
            _ => Err("Copy canceled · draft changed"),
        };
        match started {
            Ok(job) => {
                self.imports.job = Some(job);
                self.imports.failures.remove(&target.key());
            }
            Err(reason) => {
                self.copy_failure(target.key(), reason, now);
                self.resolve_drop(false, now)?;
            }
        }
        self.dirty = true;
        Ok(())
    }

    fn check_job(&mut self, now: Instant) -> io::Result<()> {
        let Some(job) = &self.imports.job else {
            return Ok(());
        };
        if !job.canceled() && now >= job.deadline {
            job.cancel();
            self.copy_failure(job.target.key(), "Copy timed out", now);
            return self.resolve_drop(false, now);
        }
        let result = match job.done.try_recv() {
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => Err("Cache writer interrupted"),
            Ok(result) => result,
        };
        let job = self.imports.job.take().unwrap();
        if job.canceled() {
            return Ok(());
        }
        let id = job.target.key();
        let success = match result {
            Ok(receipt) => {
                let last = receipt.refs.last().map(|r| r.id.clone());
                if self.drain_feed() && self.append_import(&job.target, receipt.refs) {
                    self.imports.result = Some(ImportUpdate::Committed);
                    let _ = job.accepted.try_send(());
                    if let (Some(last), Some(preview)) = (last, receipt.preview) {
                        self.imports.previews.insert(id, (last, preview));
                    }
                    true
                } else {
                    self.copy_failure(id, "Draft changed · copy canceled", now);
                    false
                }
            }
            Err(reason) => {
                self.copy_failure(id, reason, now);
                false
            }
        };
        self.dirty = true;
        self.resolve_drop(success, now)
    }

    fn resolve_drop(&mut self, success: bool, now: Instant) -> io::Result<()> {
        if let Some(transfer) = self.imports.transfer.take() {
            self.tty
                .drops
                .resolve(&mut self.tty.output(), transfer, success, now)?;
        }
        Ok(())
    }
}
