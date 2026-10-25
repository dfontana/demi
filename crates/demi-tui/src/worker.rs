//! One transport owner, one in-flight operation and bounded mailboxes. The UI
//! never joins these threads: an unresponsive host must not trap terminal
//! cleanup. A host action runs on its own thread, so a long wait (attach
//! waiting for a turn to settle) never stalls polling, hydration or interrupts.
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};

use demi_protocol::daemon::{SendMode, TranscriptResult};
use demi_protocol::ids::{AgentId, RequestId};
use demi_protocol::interaction::InteractionResponse;

use crate::app::{ActionJob, ForegroundAction, Host, HostAction, Snapshot};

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
    Action(HostAction),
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
    Action(Result<Box<dyn ActionJob>, String>),
}

pub(crate) enum ActionEvent {
    /// Run this with the terminal suspended and send back its result.
    Ready(ForegroundAction, Sender<Result<(), String>>),
    Done(Result<String, String>),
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
                        Work::Action(action) => Completion::Action(host.action(action)),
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

pub(crate) fn spawn_action(mut job: Box<dyn ActionJob>) -> Result<Receiver<ActionEvent>, String> {
    let (tx, events) = mpsc::channel();
    std::thread::Builder::new()
        .name("demi-action".into())
        .spawn(move || {
            let done = match job.prepare() {
                Ok(foreground) => {
                    let (result_tx, result) = mpsc::channel();
                    if tx.send(ActionEvent::Ready(foreground, result_tx)).is_err() {
                        return;
                    }
                    let Ok(result) = result.recv() else {
                        return;
                    };
                    job.finish(result)
                }
                Err(error) => Err(error),
            };
            let _ = tx.send(ActionEvent::Done(done));
        })
        .map_err(|e| format!("start host action: {e}"))?;
    Ok(events)
}
