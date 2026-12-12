//! The real `demi` binary against a fake daemon socket that accepts `hello`
//! but never replies (TUI finding 3): the command must fail with a transport
//! timeout instead of hanging, and must not resend the request.

use std::io::Read;
use std::os::unix::net::UnixListener;
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::common;
use common::{BIN, World};

#[test]
fn cli_times_out_on_unanswered_hello_without_retrying() {
    let world = World::socket_only();
    let runtime = world.runtime();
    std::fs::create_dir_all(&runtime).unwrap();
    let listener = UnixListener::bind(runtime.join("demid.sock")).unwrap();

    let (requests_tx, requests_rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        // Read until the client closes; never reply.
        let mut received = Vec::new();
        let _ = stream.read_to_end(&mut received);
        requests_tx.send(received).unwrap();
    });

    let mut child = world
        .cmd(BIN)
        .arg("agent")
        .arg("ls")
        .env("DEMI_RPC_TIMEOUT_MS", "200")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("demi agent ls hung on an unanswered hello");
        }
        thread::sleep(Duration::from_millis(20));
    };
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(!status.success());
    assert!(stderr.contains("demid RPC timeout"), "{stderr}");
    assert!(stderr.contains("awaiting hello"), "{stderr}");

    let received = requests_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let received = String::from_utf8(received).unwrap();
    assert_eq!(received.lines().count(), 1, "{received}");
    assert!(received.contains("\"method\":\"hello\""), "{received}");
}
