//! Keep only this TUI's unsent project drafts live. A foreground handoff can
//! outlast the daemon's abandonment grace, so renewal follows the lifetime of
//! the TUI, not its foreground state. It never sends, cancels or creates files.
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use demi_protocol::attachment::AttachmentDraft;

use super::{App, ReceiptTransport, Worker};

const RENEW: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct ProjectFiles {
    keeper: Option<Keeper>,
}

struct Keeper {
    known: Vec<AttachmentDraft>,
    changed: SyncSender<Vec<AttachmentDraft>>,
    expired: Receiver<Vec<AttachmentDraft>>,
}

impl ProjectFiles {
    pub(super) fn tick(&mut self, app: &mut App, worker: &Worker) {
        if let Some(keeper) = &self.keeper {
            for draft in keeper.expired.try_iter().flatten() {
                app.expire_project_files(&draft);
            }
        }
        let drafts = app.project_file_drafts();
        if self.keeper.is_none() && !drafts.is_empty() {
            self.keeper = Keeper::start(worker.import_transport(), RENEW);
        }
        if let Some(keeper) = &mut self.keeper
            && drafts != keeper.known
        {
            match keeper.changed.try_send(drafts.clone()) {
                Ok(()) => keeper.known = drafts,
                Err(TrySendError::Full(_)) => {} // offer the latest snapshot next tick
                Err(TrySendError::Disconnected(_)) => self.keeper = None,
            }
        }
    }
}

impl Keeper {
    fn start(transport: Arc<dyn ReceiptTransport>, interval: Duration) -> Option<Self> {
        let (changed, rx) = mpsc::sync_channel::<Vec<AttachmentDraft>>(1);
        let (tx, expired) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("demi-project-files".into())
            .spawn(move || {
                let mut drafts = Vec::new();
                let mut next = Instant::now() + interval;
                loop {
                    match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                        Ok(current) => drafts = current,
                        Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {
                            if !drafts.is_empty()
                                && let Ok(missing) =
                                    transport.retain_project_attachments(drafts.clone())
                                && !missing.is_empty()
                                && missing.iter().all(|draft| drafts.contains(draft))
                            {
                                let _ = tx.try_send(missing);
                            }
                            next = Instant::now() + interval;
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            known: Vec::new(),
            changed,
            expired,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{OperationError, OperationResult};
    use demi_protocol::control::CompactResult;
    use demi_protocol::daemon::{Disposition, SendMode};
    use demi_protocol::ids::AgentId;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Probe(AtomicUsize);

    impl ReceiptTransport for Probe {
        fn retain_project_attachments(
            &self,
            mut drafts: Vec<AttachmentDraft>,
        ) -> OperationResult<Vec<AttachmentDraft>> {
            match self.0.fetch_add(1, Ordering::Relaxed) {
                0 => Err(OperationError::Unconfirmed("missing receipt".into())),
                1 => {
                    drafts[0].draft_id = "foreign".into();
                    Ok(drafts)
                }
                _ => Ok(drafts),
            }
        }

        fn send(&self, _: AgentId, _: String, _: SendMode) -> OperationResult<Disposition> {
            panic!("renewal must not send")
        }

        fn compact(
            &self,
            _: AgentId,
            _: Option<String>,
            _: Option<u32>,
        ) -> OperationResult<CompactResult> {
            panic!("renewal must not compact")
        }
    }

    #[test]
    fn renewal_continues_offscreen_and_only_acts_on_correlated_expiry() {
        let transport = Arc::new(Probe::default());
        let keeper = Keeper::start(transport.clone(), Duration::from_millis(10)).unwrap();
        let draft = AttachmentDraft {
            id: "director".into(),
            draft_id: "mine".into(),
            cache_generation: "epoch".into(),
            authority: None,
        };
        keeper.changed.send(vec![draft.clone()]).unwrap();

        // No UI tick or active foreground reader until the reply arrives.
        assert_eq!(
            keeper.expired.recv_timeout(Duration::from_secs(5)).unwrap(),
            [draft]
        );
        assert!(transport.0.load(Ordering::Relaxed) >= 3);
    }
}
