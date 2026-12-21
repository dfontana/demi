//! The desktop feed never shares sockets, buffers or a reader with events.
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use demi_daemon::paths::Paths;
use demi_protocol::daemon::TuiAlert;

use crate::Client;

#[derive(Default)]
enum Socket {
    #[default]
    Opening,
    Live(Box<dyn FnOnce() + Send>),
    Disabled,
    Closed,
}

fn close(socket: &Mutex<Socket>) {
    if let Socket::Live(disconnect) =
        std::mem::replace(&mut *socket.lock().unwrap(), Socket::Closed)
    {
        disconnect();
    }
}

struct Feed {
    socket: Arc<Mutex<Socket>>,
    alerts: mpsc::Receiver<TuiAlert>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        close(&self.socket);
    }
}

pub(super) fn source(paths: Paths) -> demi_tui::OpenAlertFeed {
    Box::new(move || {
        let paths = paths.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let socket = Arc::new(Mutex::new(Socket::Opening));
        let mut feed = Feed {
            socket: socket.clone(),
            alerts: rx,
        };
        let _ = thread::Builder::new()
            .name("demi-alert-feed".into())
            .spawn(move || {
                if let Ok(mut client) = Client::subscribe_alerts(&paths, |disconnect| {
                    let mut socket = socket.lock().unwrap();
                    if matches!(*socket, Socket::Opening) {
                        *socket = Socket::Live(disconnect);
                        true
                    } else {
                        false
                    }
                }) {
                    while let Some(alert) = client.next_alert() {
                        if let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(alert) {
                            break;
                        }
                    }
                    close(&socket);
                } else {
                    // Unsupported daemon, disabled preference or refused
                    // subscription: no retries until a fresh acquisition.
                    *socket.lock().unwrap() = Socket::Disabled;
                }
            });
        Box::new(move || feed.next_ready())
    })
}

impl Feed {
    fn next_ready(&mut self) -> Result<TuiAlert, mpsc::TryRecvError> {
        match &*self.socket.lock().unwrap() {
            Socket::Live(_) => self.alerts.try_recv(),
            Socket::Opening | Socket::Disabled => Err(mpsc::TryRecvError::Empty),
            Socket::Closed => Err(mpsc::TryRecvError::Disconnected),
        }
    }
}
