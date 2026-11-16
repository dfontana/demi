//! A fake-harness actor wired to a loopback shim socket, shared by the actor
//! test suites.
use super::*;
use crate::daemon::test_support::{FakeDriver, record, scratch_daemon};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

pub(super) struct ConnectedActor {
    pub actor: Actor,
    pub encoded: Arc<Mutex<Vec<HarnessCommand>>>,
    pub peer: BufReader<UnixStream>,
    pub _temp: tempfile::TempDir,
}

impl ConnectedActor {
    /// A Running agent `id`, idle, launch 1, connected to a listener the test
    /// reads as the shim.
    pub async fn new(id: &str) -> Self {
        let (temp, d) = scratch_daemon();
        let id = AgentId(id.into());
        let mut agent = record(id.clone());
        agent.lifecycle = Lifecycle::Running;
        d.reg.insert_agent(&agent).unwrap();

        let socket = temp.path().join(demi_shim::paths::SHIM_SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let conn = ShimConn::connect(&socket).await.unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        let mut actor = Actor::new(d, id, Arc::default());
        let driver = FakeDriver::default();
        let encoded = driver.encoded.clone();
        actor.launch = 1;
        actor.codec = Some(Box::new(driver));
        actor.conn = Some(conn);
        actor.status = RunStatus::Idle;
        actor.notification_restored.store(true, Ordering::Relaxed);
        Self {
            actor,
            encoded,
            peer: BufReader::new(peer),
            _temp: temp,
        }
    }

    pub async fn shim_request(&mut self) -> serde_json::Value {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(1), self.peer.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
}
