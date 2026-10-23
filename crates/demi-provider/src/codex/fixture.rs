use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};

pub struct Record {
    pub path: String,
    pub headers: String,
    pub body: Vec<u8>,
}
pub enum Reply {
    Json(u16, String),
    GatedJson(u16, tokio::sync::oneshot::Receiver<()>, String),
    Sse(String),
    Hold,
}
pub struct Server {
    pub base: String,
    pub records: mpsc::UnboundedReceiver<Record>,
    worker: tokio::task::JoinHandle<()>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
}
impl Server {
    pub async fn new(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let replies = Arc::new(Mutex::new(VecDeque::from(replies)));
        let queue = replies.clone();
        let (tx, records) = mpsc::unbounded_channel();
        let worker = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let (end, length) = loop {
                    let mut buf = [0; 4096];
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..end]);
                        let length = headers
                            .lines()
                            .find_map(|l| {
                                l.split_once(':')
                                    .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                                    .map(|(_, v)| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + length {
                            break (end, length);
                        }
                    }
                };
                let headers = String::from_utf8(bytes[..end].to_vec()).unwrap();
                let path = headers
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .into();
                tx.send(Record {
                    path,
                    headers,
                    body: bytes[end + 4..end + 4 + length].to_vec(),
                })
                .unwrap();
                let reply = queue
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or(Reply::Json(503, "unexpected request".into()));
                let (status, kind, body) = match reply {
                    Reply::Json(status, body) => (status, "application/json", body),
                    Reply::GatedJson(status, gate, body) => {
                        let _ = gate.await;
                        (status, "application/json", body)
                    }
                    Reply::Sse(body) => (200, "text/event-stream", body),
                    Reply::Hold => {
                        let mut b = [0];
                        let _ = socket.read(&mut b).await;
                        continue;
                    }
                };
                let header = format!(
                    "HTTP/1.1 {status} fixture\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(body.as_bytes()).await;
            }
        });
        Self {
            base,
            records,
            worker,
            replies,
        }
    }
    pub async fn next(&mut self) -> Record {
        tokio::time::timeout(std::time::Duration::from_secs(2), self.records.recv())
            .await
            .unwrap()
            .unwrap()
    }
    pub fn push(&self, reply: Reply) {
        self.replies.lock().unwrap().push_back(reply);
    }
    pub async fn shutdown(&mut self) {
        self.worker.abort();
        let _ = (&mut self.worker).await;
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
pub fn json(value: serde_json::Value) -> Reply {
    Reply::Json(200, value.to_string())
}
