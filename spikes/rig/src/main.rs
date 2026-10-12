use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use futures::StreamExt;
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
    let body = serde_json::from_slice(&bytes[body_start..body_end])
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok(RequestRecord { path, body })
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

fn tool_response_events() -> Vec<String> {
    vec![
        json!({
            "id": "mock-response-1",
            "object": "chat.completion.chunk",
            "model": "demi-local-mock",
            "choices": [{"index": 0, "delta": {"content": "partial "}, "finish_reason": null}]
        })
        .to_string(),
        json!({
            "id": "mock-response-1",
            "object": "chat.completion.chunk",
            "model": "demi-local-mock",
            "choices": [{"index": 0, "delta": {"content": "text"}, "finish_reason": null}]
        })
        .to_string(),
        json!({
            "id": "mock-response-1",
            "object": "chat.completion.chunk",
            "model": "demi-local-mock",
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0,
                "id": "call_local_7",
                "type": "function",
                "function": {"name": "lookup", "arguments": "{\"query\":"}
            }]}, "finish_reason": null}]
        })
        .to_string(),
        json!({
            "id": "mock-response-1",
            "object": "chat.completion.chunk",
            "model": "demi-local-mock",
            "choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0,
                "function": {"arguments": "\"42\"}"}
            }]}, "finish_reason": null}]
        })
        .to_string(),
        json!({
            "id": "mock-response-1",
            "object": "chat.completion.chunk",
            "model": "demi-local-mock",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]
        })
        .to_string(),
        json!({
            "id": "mock-response-1",
            "object": "chat.completion.chunk",
            "model": "demi-local-mock",
            "choices": [],
            "usage": {"prompt_tokens": 13, "completion_tokens": 9, "total_tokens": 22}
        })
        .to_string(),
        "[DONE]".to_owned(),
    ]
}

fn final_text_events(response_id: &str, text: &str) -> Vec<String> {
    vec![
        json!({
            "id": response_id,
            "object": "chat.completion.chunk",
            "model": "demi-local-mock",
            "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]
        })
        .to_string(),
        json!({
            "id": response_id,
            "object": "chat.completion.chunk",
            "model": "demi-local-mock",
            "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
        })
        .to_string(),
        "[DONE]".to_owned(),
    ]
}

#[cfg(test)]
fn model_error_events() -> Vec<String> {
    vec![
        json!({
            "error": {
                "message": "synthetic in-band stream failure",
                "type": "server_error",
                "code": "mock_stream_failure"
            }
        })
        .to_string(),
    ]
}

#[cfg(test)]
fn single_text_event(text: &str) -> String {
    json!({
        "id": "mock-cancel-response",
        "object": "chat.completion.chunk",
        "model": "demi-local-mock",
        "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]
    })
    .to_string()
}

async fn collect_response(
    mut stream: rig_core::streaming::CompletionStream,
) -> Result<rig_core::completion::CompletionResponse, Box<rig_core::error::ProviderError>> {
    while let Some(item) = stream.next().await {
        item.map_err(Box::new)?;
    }
    stream.finish().await.map_err(Box::new)
}

#[tokio::main]
async fn main() {
    if let Err(error) = run_demo().await {
        eprintln!("Rig loopback exercise failed: {error}");
        std::process::exit(1);
    }
}

async fn run_demo() -> Result<(), Box<dyn std::error::Error>> {
    let journal = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut server = MockServer::start(
        vec![
            Reply::Events(tool_response_events()),
            Reply::Events(final_text_events("mock-response-2", "done")),
        ],
        Some(Arc::clone(&journal)),
    )
    .await?;
    let model = server.model();

    journal
        .lock()
        .expect("journal mutex is healthy")
        .push("intent:1".to_owned());
    let tool = ToolDefinition::new(
        ToolName::new("lookup").map_err(|error| format!("invalid test tool name: {error}"))?,
        "Return a local value for the given query.",
        json!({
            "type": "object",
            "properties": {"query": {"type": "string"}},
            "required": ["query"]
        }),
    );
    let original_request = CompletionRequest::new("Ask lookup for the value.").tool(tool);
    let mut stream = model
        .stream(original_request.clone())
        .map_err(|error| format!("could not construct Rig stream: {error}"))?;
    let mut text_fragments = Vec::new();
    let mut argument_fragments = Vec::new();
    let mut call_started = false;
    while let Some(item) = stream.next().await {
        match item? {
            Item::Event(StreamEvent::Start {
                kind: PartKind::ToolCall,
                ..
            }) => call_started = true,
            Item::Event(StreamEvent::Text { text, .. }) => text_fragments.push(text),
            Item::Event(StreamEvent::Arguments { json, .. }) => argument_fragments.push(json),
            _ => {}
        }
    }
    let first_response = stream.finish().await?;
    let first_request = server.next_request().await;
    assert_eq!(first_request.path, "/v1/chat/completions");
    assert_eq!(first_request.body["stream"], true);
    assert_eq!(text_fragments, ["partial ", "text"]);
    assert!(call_started, "Rig streamed a typed tool-call start");
    assert_eq!(argument_fragments, ["{\"query\":", "\"42\"}"]);
    assert_eq!(
        first_response.origin.response_id.as_deref(),
        Some("mock-response-1")
    );
    assert_eq!(first_response.usage.input_tokens, Some(13));
    assert_eq!(first_response.usage.output_tokens, Some(9));
    assert_eq!(first_response.usage.total_tokens, Some(22));

    let call = first_response
        .tool_calls()
        .next()
        .cloned()
        .ok_or("expected one normalized tool call")?;
    assert_eq!(
        call.id.provider().map(|id| id.as_str()),
        Some("call_local_7")
    );
    assert_eq!(call.function.name, "lookup");
    assert_eq!(call.function.arguments_value(), json!({"query": "42"}));

    journal
        .lock()
        .expect("journal mutex is healthy")
        .push("commit:1".to_owned());
    sleep(QUIET_WINDOW).await;
    assert_eq!(
        server.count(),
        1,
        "a tool call did not trigger another turn"
    );

    let tool_result = call.result(vec![ToolResultContent::Text(Text::new("value is 42"))]);
    assert_eq!(tool_result.call, call.id);
    let mut follow_up = original_request;
    follow_up.chat_history.push(
        first_response
            .message()
            .ok_or("assistant response has no message")?,
    );
    follow_up.chat_history.push(Message::User {
        content: vec![
            UserContent::ToolResult(tool_result),
            UserContent::Text(Text::new("Now report the result.")),
        ],
    });
    journal
        .lock()
        .expect("journal mutex is healthy")
        .push("intent:2".to_owned());
    let second_response = collect_response(
        model
            .stream(follow_up)
            .map_err(|error| format!("could not construct follow-up stream: {error}"))?,
    )
    .await?;
    let second_request = server.next_request().await;
    let tool_message = second_request.body["messages"]
        .as_array()
        .and_then(|messages| messages.iter().find(|message| message["role"] == "tool"))
        .ok_or("Rig did not convert the tool result to an OpenAI tool message")?;
    assert_eq!(tool_message["tool_call_id"], "call_local_7");
    assert_eq!(tool_message["content"], "value is 42");
    assert_eq!(second_response.choice.len(), 1);
    assert_eq!(
        server.count(),
        2,
        "only the explicit follow-up sent request two"
    );
    journal
        .lock()
        .expect("journal mutex is healthy")
        .push("commit:2".to_owned());
    let journal_entries = journal.lock().expect("journal mutex is healthy").clone();
    assert_eq!(
        journal_entries,
        [
            "intent:1",
            "network-request:1",
            "commit:1",
            "intent:2",
            "network-request:2",
            "commit:2"
        ]
    );

    println!(
        "streamed text fragments={}, tool-argument fragments={}, stable call id={}, usage={}/{}/{}; tool result preserved under same id; explicit requests=2; stub journal={:?}",
        text_fragments.len(),
        argument_fragments.len(),
        call.id,
        first_response.usage.input_tokens.unwrap_or_default(),
        first_response.usage.output_tokens.unwrap_or_default(),
        first_response.usage.total_tokens.unwrap_or_default(),
        journal_entries,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_body(message: &str) -> String {
        json!({
            "error": {
                "message": message,
                "type": "server_error",
                "code": "mock_overloaded"
            }
        })
        .to_string()
    }

    #[tokio::test]
    async fn low_level_stream_keeps_ids_usage_and_tool_results_without_tool_loop() {
        run_demo().await.expect("loopback Rig exercise succeeds");
    }

    #[tokio::test]
    async fn http_error_is_structured_and_never_retried() {
        let mut server = MockServer::start(
            vec![Reply::HttpError {
                status: 503,
                body: json_body("synthetic HTTP provider failure"),
                request_id: "mock-http-request-503",
            }],
            None,
        )
        .await
        .expect("local server binds");
        let model = server.model();
        let mut stream = model
            .stream(CompletionRequest::new("force an HTTP error"))
            .expect("low-level stream request is valid");
        let error = loop {
            match stream.next().await {
                Some(Ok(_)) => continue,
                Some(Err(error)) => break error,
                None => panic!("HTTP error should terminate the stream with an error"),
            }
        };
        assert_eq!(error.kind(), ErrorKind::ProviderResponse);
        assert_eq!(
            error
                .provider_response_status()
                .map(|status| status.as_u16()),
            Some(503)
        );
        assert_eq!(error.provider_request_id(), Some("mock-http-request-503"));
        let body = error
            .provider_response_json()
            .expect("provider body is JSON")
            .expect("provider body exists");
        assert_eq!(body["error"]["code"], "mock_overloaded");
        let final_error = stream
            .finish()
            .await
            .expect_err("finish must retain the HTTP error");
        assert_eq!(final_error.kind(), ErrorKind::ProviderResponse);
        assert_eq!(
            final_error.provider_request_id(),
            Some("mock-http-request-503")
        );
        let request = server.next_request().await;
        assert_eq!(request.path, "/v1/chat/completions");
        sleep(QUIET_WINDOW).await;
        assert_eq!(server.count(), 1, "Rig did not retry the failed request");
    }

    #[tokio::test]
    async fn in_band_stream_error_is_preserved_and_never_retried() {
        let mut server = MockServer::start(vec![Reply::Events(model_error_events())], None)
            .await
            .expect("local server binds");
        let mut stream = server
            .model()
            .stream(CompletionRequest::new("force an SSE error"))
            .expect("low-level stream request is valid");
        let error = loop {
            match stream.next().await {
                Some(Ok(_)) => continue,
                Some(Err(error)) => break error,
                None => panic!("in-band stream error should end with an error"),
            }
        };
        assert_eq!(error.kind(), ErrorKind::ProviderResponse);
        let body = error
            .provider_response_json()
            .expect("stream provider error body is JSON")
            .expect("stream provider error body exists");
        assert_eq!(body["error"]["code"], "mock_stream_failure");
        let final_error = stream
            .finish()
            .await
            .expect_err("finish must retain the SSE error");
        assert_eq!(final_error.kind(), ErrorKind::ProviderResponse);
        assert_eq!(
            final_error.provider_response_json().unwrap().unwrap()["error"]["code"],
            "mock_stream_failure"
        );
        let _request = server.next_request().await;
        sleep(QUIET_WINDOW).await;
        assert_eq!(server.count(), 1, "Rig did not retry the failed stream");
    }

    #[tokio::test]
    async fn truncated_stream_is_a_structured_terminal_error_without_retry() {
        let mut server = MockServer::start(
            vec![Reply::Events(vec![single_text_event("partial then EOF")])],
            None,
        )
        .await
        .expect("local server binds");
        let mut stream = server
            .model()
            .stream(CompletionRequest::new("force a truncated stream"))
            .expect("low-level stream request is valid");
        let error = loop {
            match stream.next().await {
                Some(Ok(_)) => continue,
                Some(Err(error)) => break error,
                None => panic!("unfinished SSE response should be truncated"),
            }
        };
        assert!(matches!(error, rig_core::error::ProviderError::Truncated));
        assert!(matches!(
            stream.finish().await,
            Err(rig_core::error::ProviderError::Truncated)
        ));
        let _request = server.next_request().await;
        sleep(QUIET_WINDOW).await;
        assert_eq!(server.count(), 1, "Rig did not replay a truncated stream");
    }

    #[tokio::test]
    async fn closed_disconnect_sender_is_not_a_client_disconnect() {
        let mut server = MockServer::start(vec![Reply::HoldWithoutBody], None)
            .await
            .expect("local server binds");
        server.task.abort(); // Simulate a mock failure before the server can observe EOF.
        assert!(!server.wait_for_disconnect().await);
    }

    #[tokio::test]
    async fn dropping_stream_cancels_the_local_http_response() {
        let mut server =
            MockServer::start(vec![Reply::HoldAfter(single_text_event("cancel me"))], None)
                .await
                .expect("local server binds");
        let mut stream = server
            .model()
            .stream(CompletionRequest::new("exercise cancellation"))
            .expect("low-level stream request is valid");
        loop {
            match stream.next().await {
                Some(Ok(Item::Event(StreamEvent::Text { text, .. }))) => {
                    assert_eq!(text, "cancel me");
                    break;
                }
                Some(Ok(_)) => continue,
                Some(Err(error)) => panic!("unexpected stream error: {error}"),
                None => panic!("response unexpectedly ended"),
            }
        }
        drop(stream);
        assert!(
            server.wait_for_disconnect().await,
            "dropping stream closes HTTP body"
        );
        sleep(QUIET_WINDOW).await;
        assert_eq!(server.count(), 1, "cancellation did not retry");
    }

    #[tokio::test]
    async fn caller_deadline_drops_the_stream_and_cancels_the_http_request() {
        let mut server = MockServer::start(vec![Reply::HoldWithoutBody], None)
            .await
            .expect("local server binds");
        let mut stream = server
            .model()
            .stream(CompletionRequest::new("exercise a caller deadline"))
            .expect("low-level stream request is valid");
        assert!(timeout(TEST_DEADLINE, stream.next()).await.is_err());
        drop(stream);
        assert!(
            server.wait_for_disconnect().await,
            "deadline drop closes HTTP body"
        );
        sleep(QUIET_WINDOW).await;
        assert_eq!(server.count(), 1, "deadline cancellation did not retry");
    }
}
