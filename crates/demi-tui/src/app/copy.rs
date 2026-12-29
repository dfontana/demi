//! Bind one terminal transaction to one deliberate gesture. A terminal write
//! isn't a receipt. A paste notification isn't permission to read again.
use super::drafts::DraftScope;
use super::imports::ImportTarget;
use super::message::Severity;
use super::{App, COPY_TOAST_DURATION, clipboard_unavailable};
use crate::terminal::clipboard::{
    ClipboardData, ClipboardError, ClipboardEvent, ClipboardId, ClipboardMime, ClipboardMode,
    ClipboardResult, PasteGrant, TextWrite,
};
use std::io;
use std::time::{Duration, Instant};

pub(super) const SENT: &str = "Copy sent · unconfirmed";

#[derive(Clone, Copy)]
pub(super) enum CopyOutcome {
    Confirmed,
    Sent,
}

#[derive(Clone)]
pub(super) enum Feedback {
    Selection,
    Report(String),
    Diagnostic(&'static str),
}

#[derive(Clone, PartialEq, Eq)]
struct Destination {
    scope: DraftScope,
    visit: u64,
    revision: u64,
}

enum Intent {
    Copy(Feedback),
    Paste(Destination),
    Image(ImportTarget),
}

#[derive(Default)]
pub(super) struct Transfers {
    // The single owner-command lane can have one /copy awaiting its text.
    pub(super) assistant_requested: bool,
    // At most one deliberate copy can wait for this acquisition's probe.
    waiting: Option<(String, Feedback)>,
    pending: Option<(ClipboardId, Intent)>,
    enabled: Option<Destination>,
}

impl App {
    pub(super) fn paste_pending(&self) -> bool {
        matches!(
            self.copies.pending,
            Some((_, Intent::Paste(_) | Intent::Image(_)))
        )
    }

    pub(super) fn copy_report(&mut self, text: String, confirmation: String) {
        self.request_copy(text, Feedback::Report(confirmation), Instant::now());
    }

    pub(super) fn request_copy(&mut self, text: String, target: Feedback, now: Instant) {
        match self.begin_copy(text, &target, now) {
            Ok(Some(outcome)) => self.final_copy(target, Ok(outcome), now),
            Ok(None) => {
                if self.copies.waiting.is_some() && matches!(target, Feedback::Report(_)) {
                    self.notice(Severity::Info, "Copying…");
                }
            }
            Err(error) => self.final_copy(target, Err(clipboard_unavailable(error)), now),
        }
    }

    /// None means we still need either the mode report or a matching receipt.
    pub(super) fn begin_copy(
        &mut self,
        text: String,
        target: &Feedback,
        now: Instant,
    ) -> Result<Option<CopyOutcome>, String> {
        #[cfg(any(test, feature = "integration-test-support"))]
        if let Some(sink) = &mut self.clipboard {
            return sink.set_text(text).map(|()| Some(CopyOutcome::Confirmed));
        }
        if !self.tty.direct() {
            return Err("terminal route unverified".into());
        }
        if self.copies.waiting.is_some() {
            return Err(ClipboardError::Busy.to_string());
        }
        match self
            .tty
            .clipboard
            .write_text(&text, now, Duration::from_secs(5))
            .map_err(|e| e.to_string())?
        {
            TextWrite::AwaitMode => self.copies.waiting = Some((text, target.clone())),
            TextWrite::Osc52(mut frame) => {
                let sent = self.tty.emit(&frame);
                frame.fill(0);
                sent.map_err(|_| "copy unconfirmed")?;
                return Ok(Some(CopyOutcome::Sent));
            }
            TextWrite::Osc5522(action) => {
                if self.tty.emit(&action.bytes).is_err() {
                    self.tty.clipboard.cancel(&action.id);
                    return Err("copy unconfirmed".into());
                }
                self.copies.pending = Some((action.id.clone(), Intent::Copy(target.clone())));
            }
        }
        Ok(None)
    }

    fn paste_destination(&self) -> Option<Destination> {
        if let Some((root, visit, revision)) = self.painted_project_input() {
            return Some(Destination {
                scope: DraftScope::NewProject(root),
                visit,
                revision,
            });
        }
        if !self.composer_owns_input() || !self.editor.is_inserting() || self.action.is_some() {
            return None;
        }
        let scope = self.current_prompt_scope()?;
        if self.live_composer_address().as_ref() != Some(&scope) {
            return None;
        }
        Some(Destination {
            visit: u64::from(self.conversation_generation(scope.writer()?)),
            scope,
            revision: self.editor_revision,
        })
    }

    pub(super) fn tick_copies(&mut self, now: Instant) -> io::Result<()> {
        for event in self.tty.clipboard.expire(now) {
            self.clipboard_event(event, now);
        }
        let mode = self.tty.clipboard.mode();
        if matches!(
            mode,
            ClipboardMode::SupportedDisabled | ClipboardMode::SupportedEnabled
        ) {
            // Arm an eligible draft before a deferred write can make the
            // clipboard busy, including when the mode was already set.
            self.sync_paste_events(mode)?;
        }
        if mode != ClipboardMode::Querying
            && let Some((text, target)) = self.copies.waiting.take()
        {
            self.request_copy(text, target, now);
        }
        Ok(())
    }

    fn sync_paste_events(&mut self, mode: ClipboardMode) -> io::Result<()> {
        let next = self.paste_destination();
        let changed = self.copies.enabled != next;
        let entering = changed && self.copies.enabled.is_none();
        if changed {
            self.tty.clipboard.discard_offer();
            if matches!(
                self.copies.pending,
                Some((_, Intent::Paste(_) | Intent::Image(_)))
            ) {
                self.cancel_copies("Paste canceled · draft changed");
            }
            self.copies.enabled = next;
        }
        let enable = self.copies.enabled.is_some();
        if (entering || enable != (mode == ClipboardMode::SupportedEnabled))
            && let Ok(bytes) = self.tty.clipboard.set_paste_events(enable)
        {
            self.tty.emit(&bytes)?;
        }
        Ok(())
    }

    pub(super) fn clipboard_frame(&mut self, body: &[u8], now: Instant) {
        if self.tty.direct()
            && let Some(event) = self.tty.clipboard.on_osc_body(body, now)
        {
            self.clipboard_event(event, now);
        }
    }

    fn paste_notice(
        &mut self,
        target: &Destination,
        severity: Severity,
        message: impl Into<String>,
    ) {
        if let DraftScope::NewProject(root) = &target.scope {
            if self.project_prompt_stash_scope() == Some((root.clone(), target.visit)) {
                self.project_local_feedback(severity, message.into());
            }
        } else {
            self.notice(severity, message);
        }
    }

    fn redeem(&mut self, grant: PasteGrant, now: Instant) {
        let Some(target) = self.paste_destination() else {
            return;
        };
        if self.copies.enabled.as_ref() != Some(&target) {
            return;
        }
        // Once a drop has a visible destination, keep that disclosure and
        // the transfer exclusive. Never queue a grant for later redemption.
        if self.tty.drops.hovering() || self.import_pending() {
            self.paste_notice(
                &target,
                Severity::Warning,
                "Paste skipped · finish copy first",
            );
            return;
        }
        let (mime, intent) = if grant.offers(ClipboardMime::TextPlain) {
            (ClipboardMime::TextPlain, Intent::Paste(target.clone()))
        } else if let Some(mime) = [ClipboardMime::Png, ClipboardMime::Jpeg]
            .into_iter()
            .find(|&m| grant.offers(m))
            && let Some(draft) = self.image_target()
            && self.paste_destination().as_ref() == Some(&target)
        {
            (mime, Intent::Image(draft))
        } else {
            self.paste_notice(
                &target,
                Severity::Warning,
                "No supported clipboard format for this draft",
            );
            return;
        };
        match self
            .tty
            .clipboard
            .read(grant, mime, now, Duration::from_secs(15))
        {
            Ok(action) if self.tty.emit(&action.bytes).is_ok() => {
                self.copies.pending = Some((action.id.clone(), intent));
            }
            Ok(action) => {
                self.tty.clipboard.cancel(&action.id);
                self.paste_notice(&target, Severity::Error, "Clipboard read failed");
            }
            Err(error) => {
                self.paste_notice(&target, Severity::Warning, clipboard_unavailable(error))
            }
        }
    }

    fn clipboard_event(&mut self, event: ClipboardEvent, now: Instant) {
        match event {
            ClipboardEvent::Paste(grant) => self.redeem(grant, now),
            ClipboardEvent::Completed { id, result } => {
                if !self
                    .copies
                    .pending
                    .as_ref()
                    .is_some_and(|(pending, _)| pending == &id)
                {
                    return;
                }
                let (_, intent) = self.copies.pending.take().unwrap();
                match (intent, result) {
                    (Intent::Copy(target), ClipboardResult::Copied) => {
                        self.final_copy(target, Ok(CopyOutcome::Confirmed), now)
                    }
                    (Intent::Paste(target), ClipboardResult::Read(ClipboardData::Text(text))) => {
                        if self.paste_destination().as_ref() == Some(&target) {
                            self.paste(&text);
                        }
                    }
                    (Intent::Image(draft), ClipboardResult::Read(ClipboardData::Png(bytes))) => {
                        self.paste_image(draft, image::ImageFormat::Png, bytes, now);
                    }
                    (Intent::Image(draft), ClipboardResult::Read(ClipboardData::Jpeg(bytes))) => {
                        self.paste_image(draft, image::ImageFormat::Jpeg, bytes, now);
                    }
                    (intent, ClipboardResult::Failed(error)) => {
                        let reason = match error {
                            ClipboardError::TimedOut => "Clipboard unconfirmed · timed out".into(),
                            _ => error.to_string(),
                        };
                        self.clipboard_failure(intent, &reason, now);
                    }
                    (intent, _) => {
                        self.clipboard_failure(intent, "Invalid clipboard response", now)
                    }
                }
            }
        }
        self.dirty = true;
    }

    pub(super) fn cancel_copies(&mut self, reason: &str) {
        self.tty.clipboard.discard_offer();
        if let Some((_, target)) = self.copies.waiting.take() {
            self.final_copy(target, Err("Copy canceled".into()), Instant::now());
        }
        if let Some((id, intent)) = self.copies.pending.take() {
            self.tty.clipboard.cancel(&id);
            self.clipboard_failure(intent, reason, Instant::now());
        }
    }

    fn clipboard_failure(&mut self, intent: Intent, message: &str, now: Instant) {
        match intent {
            Intent::Copy(target) => self.final_copy(target, Err(message.into()), now),
            Intent::Paste(target) => self.paste_notice(&target, Severity::Warning, message),
            Intent::Image(target) => self.image_failure(&target, message, now),
        }
    }

    fn final_copy(&mut self, target: Feedback, result: Result<CopyOutcome, String>, now: Instant) {
        match (target, result) {
            (Feedback::Diagnostic(label), result) => self.finish_diagnostic_copy(label, result),
            (Feedback::Report(message), Ok(CopyOutcome::Confirmed)) => {
                self.notice(Severity::Info, message)
            }
            (Feedback::Report(_), Ok(CopyOutcome::Sent)) => self.notice(Severity::Info, SENT),
            (Feedback::Selection, Ok(outcome)) => {
                self.copied_until = Some((now + COPY_TOAST_DURATION, outcome))
            }
            (_, Err(message)) => self.notice(Severity::Error, message),
        }
        self.dirty = true;
    }
}
