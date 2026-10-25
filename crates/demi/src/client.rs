//! A blocking JSON-RPC client for `demid.sock`, with daemon auto-start
//! (DESIGN §5 Start race and version skew).

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use demi_daemon::paths::Paths;
use demi_daemon::util::{Result, ctx};
use demi_protocol::PROTOCOL_VERSION;
use demi_protocol::daemon::RpcError;
use demi_protocol::ids::AgentId;
use nix::fcntl::{Flock, FlockArg};
use serde_json::{Value, json};

const START_WAIT: Duration = Duration::from_secs(10);

pub struct Client {
    r: BufReader<UnixStream>,
    w: UnixStream,
    next: u64,
}

impl Client {
    fn open(paths: &Paths) -> std::io::Result<Client> {
        let s = UnixStream::connect(paths.socket())?;
        Ok(Client {
            w: s.try_clone()?,
            r: BufReader::new(s),
            next: 0,
        })
    }

    /// Connects to a running daemon without starting one or saying hello.
    pub fn raw(paths: &Paths) -> Result<Client> {
        Self::open(paths).map_err(|_| "demid is not running".to_owned())
    }

    /// Connects and says hello, starting the daemon first if none is
    /// running. Concurrent clients serialize on `start.lock`, so at most
    /// one starts a daemon; the daemon itself holds `demid.lock`.
    pub fn connect(paths: &Paths) -> Result<Client> {
        let mut c = match Self::open(paths) {
            Ok(c) => c,
            Err(_) => start(paths)?,
        };
        c.hello()?;
        Ok(c)
    }

    fn hello(&mut self) -> Result<()> {
        self.call(
            "hello",
            json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
        )
        .map(drop)
        .map_err(|e| {
            if e.contains("protocol") {
                format!("{e}\n(the running daemon is a different version)")
            } else {
                e
            }
        })
    }

    pub fn attach_begin(&mut self, id: &AgentId, force: bool) -> Result<Value> {
        self.call("attach.begin", json!({"id": id, "force": force}))
    }

    pub fn attach_end(&mut self, id: &AgentId, lease_id: &str) -> Result<Value> {
        self.call("attach.end", json!({"id": id, "leaseId": lease_id}))
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next += 1;
        let id = self.next;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.w
            .write_all(format!("{req}\n").as_bytes())
            .map_err(ctx("send"))?;
        loop {
            let mut line = String::new();
            if self.r.read_line(&mut line).map_err(ctx("receive"))? == 0 {
                return Err("demid closed the connection".into());
            }
            let v: Value = serde_json::from_str(&line).map_err(ctx("bad reply"))?;
            // Notifications are for subscribers; the CLI doesn't subscribe.
            if v["id"] != id {
                continue;
            }
            if let Some(e) = v.get("error") {
                let e: RpcError = serde_json::from_value(e.clone()).map_err(ctx("bad error"))?;
                return Err(e.message);
            }
            return Ok(v["result"].clone());
        }
    }
}

fn start(paths: &Paths) -> Result<Client> {
    demi_shim::private_dir(&paths.runtime)?;
    let f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(paths.runtime.join("start.lock"))
        .map_err(ctx("start.lock"))?;
    let _lock =
        Flock::lock(f, FlockArg::LockExclusive).map_err(|(_, e)| format!("start.lock: {e}"))?;
    // Another client may have started it while we waited for the lock.
    if let Ok(c) = Client::open(paths) {
        return Ok(c);
    }
    std::fs::create_dir_all(&paths.state).map_err(ctx("state dir"))?;
    let log_path = paths.state.join("demid.log");
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
        .map_err(ctx("demid.log"))?;
    let exe = std::env::current_exe().map_err(ctx("current exe"))?;
    let mut child = Command::new(exe)
        .arg("daemon")
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(ctx("demid.log"))?)
        .stderr(log)
        .spawn()
        .map_err(ctx("start demid"))?;
    let end = Instant::now() + START_WAIT;
    while Instant::now() < end {
        if let Ok(c) = Client::open(paths) {
            return Ok(c);
        }
        if let Ok(Some(st)) = child.try_wait() {
            let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
            let tail: Vec<&str> = tail.lines().rev().take(5).collect();
            return Err(format!(
                "demid exited ({st}): {}",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!(
        "demid did not start within {}s; see {}",
        START_WAIT.as_secs(),
        log_path.display()
    ))
}
