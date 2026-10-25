//! One transport owner, one in-flight operation and bounded mailboxes. The UI
//! never joins this thread: an unresponsive host must not trap terminal cleanup.
use std::sync::mpsc::{self, Receiver, SyncSender};

use demi_protocol::daemon::{SendMode, TranscriptResult};
use demi_protocol::ids::{AgentId, RequestId};
use demi_protocol::interaction::InteractionResponse;

use crate::app::{ForegroundAction, Host, HostAction, Snapshot};

pub(crate) enum Work {
    Snapshot,
    Hydrate(AgentId),
    Send {
        id: AgentId,
        text: String,
        mode: SendMode,
        revision: u64,
    },
    Interrupt(AgentId),
    Respond {
        id: RequestId,
        response: InteractionResponse,
        revision: u64,
    },
    Prepare(HostAction),
    Finish(Result<(), String>),
}

pub(crate) enum Completion {
    Snapshot(Result<Snapshot, String>),
    Hydrated(AgentId, Result<TranscriptResult, String>),
    Sent {
        revision: u64,
        result: Result<(), String>,
    },
    Interrupted(Result<(), String>),
    Responded {
        id: RequestId,
        revision: u64,
        result: Result<(), String>,
    },
    Prepared(Result<ForegroundAction, String>),
    Finished(Result<(), String>),
}

pub(crate) struct Worker {
    pub(crate) commands: SyncSender<Work>,
    pub(crate) replies: Receiver<Completion>,
}

impl Worker {
    pub(crate) fn start(mut host: impl Host + Send + 'static) -> Result<Self, String> {
        let (commands, rx) = mpsc::sync_channel(1);
        let (tx, replies) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("demi-host".into())
            .spawn(move || {
                while let Ok(work) = rx.recv() {
                    let reply = match work {
                        Work::Snapshot => Completion::Snapshot(host.snapshot()),
                        Work::Hydrate(id) => {
                            let result = host.hydrate(&id);
                            Completion::Hydrated(id, result)
                        }
                        Work::Send {
                            id,
                            text,
                            mode,
                            revision,
                        } => Completion::Sent {
                            revision,
                            result: host.send(&id, text, mode),
                        },
                        Work::Interrupt(id) => Completion::Interrupted(host.interrupt(&id)),
                        Work::Respond {
                            id,
                            response,
                            revision,
                        } => {
                            let result = host.respond(&id, response);
                            Completion::Responded {
                                id,
                                revision,
                                result,
                            }
                        }
                        Work::Prepare(action) => Completion::Prepared(host.prepare_action(action)),
                        Work::Finish(result) => Completion::Finished(host.finish_action(result)),
                    };
                    if tx.send(reply).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("start host worker: {e}"))?;
        Ok(Self { commands, replies })
    }
}
