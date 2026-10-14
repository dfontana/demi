#![allow(dead_code, unused_imports)]
#[cfg(test)]
mod more_tests;
#[cfg(test)]
mod tests;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use futures_util::StreamExt;
use rig_core::completion::{CompletionRequest, ToolDefinition};
#[cfg(test)]
use rig_core::error::ErrorKind;
use rig_core::message::{Message, Text, ToolName, ToolResultContent, UserContent};
use rig_core::providers::openai::OpenAIConfig;
use rig_core::streaming::{Item, PartKind, StreamEvent};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

const QUIET_WINDOW: Duration = Duration::from_millis(120);
#[cfg(test)]
const TEST_DEADLINE: Duration = Duration::from_millis(50);

#[derive(Debug)]
struct RequestRecord {
    path: String,
    body: Value,
    // Deep tool schemas cannot be decoded as a whole-wire Value; retain the
    // actual bytes for the schema-depth transport regression.
    raw_body: Vec<u8>,
}

#[allow(dead_code)]
enum Reply {
    Events(Vec<String>),
    HttpError {
        status: u16,
        body: String,
        request_id: &'static str,
    },
    HoldAfter(String),
    HoldRaw(Vec<u8>),
    HttpErrorHeadersOnly,
    HoldWithoutBody,
}

struct MockServer {
    base_url: String,
    request_count: Arc<AtomicUsize>,
    request_rx: mpsc::UnboundedReceiver<RequestRecord>,
    #[cfg_attr(not(test), allow(dead_code))]
    disconnected_rx: Option<oneshot::Receiver<()>>,
    task: JoinHandle<()>,
}

impl MockServer {
    async fn start(
        replies: Vec<Reply>,
        journal: Option<Arc<Mutex<Vec<String>>>>,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let request_count = Arc::new(AtomicUsize::new(0));
        let server_count = Arc::clone(&request_count);
        let (request_tx, request_rx) = mpsc::unbounded_channel();
        let (disconnected_tx, disconnected_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut disconnected_tx = Some(disconnected_tx);
            let mut scripted = replies.into_iter();
            let mut index = 0;
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                server_count.fetch_add(1, Ordering::SeqCst);
                let Ok(record) = read_request(&mut socket).await else {
                    return;
                };
                if let Some(journal) = &journal {
                    let mut entries = journal.lock().expect("journal mutex is healthy");
                    let expected_intent = format!("intent:{}", index + 1);
                    let network_request = if entries.contains(&expected_intent) {
                        format!("network-request:{}", index + 1)
                    } else {
                        format!("request-before-intent:{}", index + 1)
                    };
                    entries.push(network_request);
                }
                if request_tx.send(record).is_err() {
                    return;
                }
                let reply = scripted.next().unwrap_or_else(|| Reply::HttpError {
                    status: 503,
                    body: json!({"error": {"code": "unexpected_extra_request"}}).to_string(),
                    request_id: "mock-unexpected-retry",
                });
                let disconnected = disconnected_tx.take();
                serve_reply(&mut socket, reply, disconnected).await;
                index += 1;
            }
        });
        Ok(Self {
            base_url: format!("http://{address}/v1"),
            request_count,
            request_rx,
            disconnected_rx: Some(disconnected_rx),
            task,
        })
    }

    fn model(&self) -> rig_core::driver::Model<rig_core::providers::openai::wire::Chat> {
        let http = rig_reqwest::ReqwestClient::from(
            rig_reqwest::reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("proxy-free local reqwest client builds"),
        );
        OpenAIConfig::new("synthetic-loopback-test-token-not-a-credential")
            .with_base_url(self.base_url.clone())
            .connect(http)
            .chat("demi-local-mock")
    }

    async fn next_request(&mut self) -> RequestRecord {
        timeout(Duration::from_secs(2), self.request_rx.recv())
            .await
            .expect("mock HTTP request arrived before timeout")
            .expect("mock server request channel remains open")
    }

    #[cfg_attr(not(test), allow(dead_code))]
    async fn wait_for_disconnect(&mut self) -> bool {
        let Some(receiver) = self.disconnected_rx.take() else {
            return false;
        };
        matches!(timeout(Duration::from_secs(2), receiver).await, Ok(Ok(())))
    }

    fn count(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_request(socket: &mut TcpStream) -> std::io::Result<RequestRecord> {
    let mut bytes = Vec::new();
    let mut scratch = [0; 4096];
    let (header_end, content_length) = loop {
        let read = socket.read(&mut scratch).await?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "client closed before request body was read",
            ));
        }
        bytes.extend_from_slice(&scratch[..read]);
        let Some(header_end) = find_bytes(&bytes, b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8_lossy(&bytes[..header_end]);
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        if bytes.len() >= header_end + 4 + content_length {
            break (header_end, content_length);
        }
    };

    let header_text = String::from_utf8_lossy(&bytes[..header_end]);
    let first_line = header_text.lines().next().unwrap_or_default();
    let path = first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    let body_start = header_end + 4;
    let body_end = body_start + content_length;
    let raw_body = bytes[body_start..body_end].to_vec();
    let body = serde_json::from_slice(&raw_body)
        .or_else(|_| {
            // Only the test fixture needs this fallback: preserve the raw schema
            // for the depth test while continuing to expose shallow fields as Value.
            let mut fields: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
                serde_json::from_slice(&raw_body)?;
            fields.remove("tools");
            serde_json::from_slice(&serde_json::to_vec(&fields)?)
        })
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok(RequestRecord {
        path,
        body,
        raw_body,
    })
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

async fn serve_reply(
    socket: &mut TcpStream,
    reply: Reply,
    disconnected_tx: Option<oneshot::Sender<()>>,
) {
    match reply {
        Reply::Events(events) => {
            if write_chunked_headers(socket, 200, "OK", "text/event-stream", None)
                .await
                .is_err()
            {
                return;
            }
            for event in events {
                if write_sse_event(socket, &event).await.is_err() {
                    return;
                }
                sleep(Duration::from_millis(8)).await;
            }
            let _ = write_chunk(socket, &[]).await;
        }
        Reply::HttpError {
            status,
            body,
            request_id,
        } => {
            let reason = match status {
                429 => "Too Many Requests",
                503 => "Service Unavailable",
                _ => "Error",
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\n\
                 Content-Type: application/json\r\n\
                 Content-Length: {}\r\n\
                 x-request-id: {request_id}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.flush().await;
        }
        Reply::HttpErrorHeadersOnly => {
            let _ = socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 999999999\r\nConnection: close\r\n\r\n").await;
            wait_for_client_close(socket, disconnected_tx).await;
        }
        Reply::HoldRaw(bytes) => {
            if write_chunked_headers(socket, 200, "OK", "text/event-stream", None)
                .await
                .is_err()
                || write_chunk(socket, &bytes).await.is_err()
            {
                return;
            }
            wait_for_client_close(socket, disconnected_tx).await;
        }
        Reply::HoldAfter(event) => {
            if write_chunked_headers(socket, 200, "OK", "text/event-stream", None)
                .await
                .is_err()
                || write_sse_event(socket, &event).await.is_err()
            {
                return;
            }
            wait_for_client_close(socket, disconnected_tx).await;
        }
        Reply::HoldWithoutBody => {
            if write_chunked_headers(socket, 200, "OK", "text/event-stream", None)
                .await
                .is_err()
            {
                return;
            }
            wait_for_client_close(socket, disconnected_tx).await;
        }
    }
}

async fn write_chunked_headers(
    socket: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: Option<&str>,
) -> std::io::Result<()> {
    let extra_headers = extra_headers.unwrap_or_default();
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Transfer-Encoding: chunked\r\n\
         Connection: close\r\n\
         {extra_headers}\r\n"
    );
    socket.write_all(response.as_bytes()).await?;
    socket.flush().await
}

async fn write_sse_event(socket: &mut TcpStream, data: &str) -> std::io::Result<()> {
    let event = format!("data: {data}\n\n");
    write_chunk(socket, event.as_bytes()).await?;
    socket.flush().await
}

async fn write_chunk(socket: &mut TcpStream, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.is_empty() {
        return socket.write_all(b"0\r\n\r\n").await;
    }
    let prefix = format!("{:x}\r\n", bytes.len());
    socket.write_all(prefix.as_bytes()).await?;
    socket.write_all(bytes).await?;
    socket.write_all(b"\r\n").await
}

async fn wait_for_client_close(
    socket: &mut TcpStream,
    disconnected_tx: Option<oneshot::Sender<()>>,
) {
    let mut byte = [0; 1];
    let disconnected = matches!(
        timeout(Duration::from_secs(3), socket.read(&mut byte)).await,
        Ok(Ok(0)) | Ok(Err(_))
    );
    if disconnected && let Some(sender) = disconnected_tx {
        let _ = sender.send(());
    }
}
