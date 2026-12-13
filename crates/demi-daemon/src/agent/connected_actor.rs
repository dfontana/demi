//! A fake-driver actor with real async pipe endpoints (no child process).
use super::*;
use crate::daemon::test_support::{FakeDriver, record, scratch_daemon};
use crate::journal::Journal;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, BufReader, DuplexStream};

pub(super) struct ConnectedActor {
    pub actor: Actor,
    pub encoded: Arc<Mutex<Vec<HarnessCommand>>>,
    pub journal: PathBuf,
    peer: BufReader<DuplexStream>,
    _temp: tempfile::TempDir,
}

impl ConnectedActor {
    pub fn new(id: &str) -> Self {
        Self::for_agent(record(id.into()))
    }

    pub fn for_agent(mut agent: AgentRecord) -> Self {
        let (temp, d) = scratch_daemon();
        let id = agent.id.clone();
        agent.lifecycle = Lifecycle::Running;
        d.reg.insert_agent(&agent).unwrap();
        d.reg.insert_launch(&id, 1).unwrap();

        let journal = temp.path().join(crate::paths::events_log(1));
        let (stdin, peer) = tokio::io::duplex(1024);
        let conn = Stdio::new(
            Journal::create(&journal).unwrap(),
            stdin,
            tokio::io::empty(),
            tokio::io::empty(),
        );
        let mut actor = Actor::new(d, id, Arc::default());
        let driver = FakeDriver::default();
        let encoded = driver.encoded.clone();
        actor.launch = 1;
        actor.codec = Some(Box::new(driver));
        actor.conn = Some(conn);
        actor.status = RunStatus::Idle;
        actor.rpc_live.store(true, Ordering::Relaxed);
        actor.notification_restored.store(true, Ordering::Relaxed);
        Self {
            actor,
            encoded,
            journal,
            peer: BufReader::new(peer),
            _temp: temp,
        }
    }

    pub async fn stdin_write(&mut self) -> String {
        let event = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let event = next_pipe(&mut self.actor.conn).await;
                if matches!(event, PipeEvent::Write(..)) {
                    return event;
                }
                self.actor.pipe_event(event).await;
            }
        })
        .await
        .unwrap();
        self.actor.pipe_event(event).await;
        self.read_stdin().await
    }

    pub async fn read_stdin(&mut self) -> String {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(1), self.peer.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        line
    }
}
