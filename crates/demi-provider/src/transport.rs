//! A byte budget at the HTTP boundary, before Rig's SSE framer or error-body reader.
//! This adapter uses reqwest for HTTP and Rig for OpenAI wire framing/decoding.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use bytes::Bytes;
use demi_core::{ContextRole, ProposedToolCall, ProviderRequest, ProviderResponse};
use futures_util::StreamExt;
use rig_http::http_client::{
    self, BoxedStream, HeaderMap, HttpClientExt, LazyBody, MultipartForm, Request, Response,
    StreamingResponse, framing::SseFramer,
};
use rig_reqwest::reqwest;
use serde_json::{Value, value::RawValue};

// Includes SSE framing, heartbeats, reasoning and all provider bytes, not just
// the decoded text deltas. The response is never collected to determine its size.
const MAX_WIRE_BYTES: usize = 128 * 1024;
// 64 KiB of projected text may expand 6x for JSON control-character escapes;
// 16 tools can add 2 KiB of descriptions (also 6x) and 4 KiB of schemas
// (at most 2x from reserialization) each. Keep this finite and above those
// combined bounds; never send or repair an over-budget request.
const MAX_REQUEST_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub(crate) struct BoundedHttp {
    client: reqwest::Client,
    over_limit: Arc<AtomicBool>,
    invalid_wire: Arc<AtomicBool>,
    // Rig truncates and counter-renames historical IDs, including repeated
    // receipts. Restore by validated pair occurrence, never by a lossy ID map.
    original_calls: Vec<ProposedToolCall>,
    responses: bool,
}

impl BoundedHttp {
    pub(crate) fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            over_limit: Arc::new(AtomicBool::new(false)),
            invalid_wire: Arc::new(AtomicBool::new(false)),
            original_calls: Vec::new(),
            responses: false,
        }
    }

    pub(crate) fn responses(mut self, responses: bool) -> Self {
        self.responses = responses;
        self
    }

    pub(crate) fn preserve_ids(mut self, request: &ProviderRequest) -> Result<Self, ()> {
        for message in &request.context {
            if message.role != ContextRole::AssistantCalls {
                continue;
            }
            let response: ProviderResponse = serde_json::from_str(&message.text).map_err(|_| ())?;
            self.original_calls.extend(response.tool_calls);
        }
        Ok(self)
    }

    pub(crate) fn exceeded(&self) -> bool {
        self.over_limit.load(Ordering::Relaxed)
    }

    pub(crate) fn invalid_wire(&self) -> bool {
        self.invalid_wire.load(Ordering::Relaxed)
    }
}

// Rig's Chat fold may synthesize a UUID for a missing/duplicate wire call ID.
// Verify the original *framed* SSE identity first; never accept a synthesized
// ID as a provider receipt. Rig still owns the SSE framing and Chat decoding.
struct CallIds {
    framer: SseFramer,
    by_index: HashMap<u64, Option<String>>,
    seen: HashSet<String>,
}

impl CallIds {
    fn new() -> Self {
        Self {
            framer: SseFramer::new(),
            by_index: HashMap::new(),
            seen: HashSet::new(),
        }
    }

    fn response_call(&mut self, index: u64, item: &Value) -> bool {
        let Some(id) = item.get("call_id").and_then(Value::as_str) else {
            return false;
        };
        if !super::valid_id(id) {
            return false;
        }
        if let Some(old) = self.by_index.get(&index) {
            return old.as_deref() == Some(id);
        }
        if !self.seen.insert(id.to_owned()) {
            return false;
        }
        self.by_index.insert(index, Some(id.to_owned()));
        true
    }

    fn push(&mut self, chunk: &[u8]) -> bool {
        let events: Vec<_> = self.framer.push(chunk).collect();
        for event in events {
            if event.data.trim() == "[DONE]" {
                if self.by_index.values().any(Option::is_none) {
                    return false;
                }
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&event.data) else {
                return false;
            };
            if matches!(
                value.get("type").and_then(Value::as_str),
                Some("response.output_item.added" | "response.output_item.done")
            ) && value.pointer("/item/type").and_then(Value::as_str) == Some("function_call")
            {
                let Some(index) = value.get("output_index").and_then(Value::as_u64) else {
                    return false;
                };
                if !self.response_call(index, &value["item"]) {
                    return false;
                }
            }
            // Snapshot-only completions are legal Responses SSE too. Check the original
            // call receipt even when there were no added/delta events for Rig to fold.
            if let Some(output) = value.pointer("/response/output").and_then(Value::as_array) {
                for (index, item) in output.iter().enumerate() {
                    if item.get("type").and_then(Value::as_str) == Some("function_call")
                        && !self.response_call(index as u64, item)
                    {
                        return false;
                    }
                }
            }
            if let Some(choices) = value.get("choices").and_then(serde_json::Value::as_array) {
                for choice in choices {
                    if let Some(calls) = choice.pointer("/delta/tool_calls") {
                        let Some(calls) = calls.as_array() else {
                            return false;
                        };
                        for call in calls {
                            let Some(index) = call.get("index").and_then(serde_json::Value::as_u64)
                            else {
                                return false;
                            };
                            let existing = self.by_index.entry(index).or_default();
                            if let Some(id) = call.get("id") {
                                let Some(id) = id.as_str() else {
                                    return false;
                                };
                                if let Some(old) = existing {
                                    if old != id {
                                        return false;
                                    }
                                } else {
                                    if !self.seen.insert(id.to_owned()) {
                                        return false;
                                    }
                                    *existing = Some(id.to_owned());
                                }
                            }
                        }
                    }
                }
            }
        }
        true
    }
}

fn unsupported() -> http_client::Error {
    http_client::Error::instance(std::io::Error::other(
        "only streamed requests are supported by this provider",
    ))
}

impl HttpClientExt for BoundedHttp {
    // Deliberately fail closed if a future Rig change switches this path to a
    // buffered reply. No call may bypass the byte budget via unary/multipart.
    #[allow(clippy::manual_async_fn)] // Trait requires a 'static future, not one borrowing self.
    fn send<T, U>(
        &self,
        _req: Request<T>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + Send + 'static
    where
        T: Into<Bytes> + Send,
        U: From<Bytes> + Send + 'static,
    {
        async { Err(unsupported()) }
    }

    #[allow(clippy::manual_async_fn)] // Trait requires a 'static future, not one borrowing self.
    fn send_multipart<U>(
        &self,
        _req: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + Send + 'static
    where
        U: From<Bytes> + Send + 'static,
    {
        async { Err(unsupported()) }
    }

    #[allow(clippy::result_large_err)] // Rig's public HTTP error includes unboxed headers.
    fn send_streaming<T>(
        &self,
        req: Request<T>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + Send
    where
        T: Into<Bytes> + Send,
    {
        let client = self.client.clone();
        let over_limit = Arc::clone(&self.over_limit);
        let invalid_wire = Arc::clone(&self.invalid_wire);
        let original_calls = self.original_calls.clone();
        let responses = self.responses;
        async move {
            let (parts, body) = req.into_parts();
            let body: Bytes = body.into();
            if body.len() > MAX_REQUEST_BYTES {
                return Err(unsupported());
            }
            let body = if responses && !original_calls.is_empty() {
                repair_responses_ids(&body, &original_calls)?
            } else if !original_calls.is_empty() {
                // Only decode history: schemas were already validated independently
                // before Rig built the wire request. Re-decoding the enclosing
                // document as Value would charge wire nesting to deep schemas.
                let mut fields: BTreeMap<String, Box<RawValue>> =
                    serde_json::from_slice(&body).map_err(|_| unsupported())?;
                let raw_messages = fields.remove("messages").ok_or_else(unsupported)?;
                let mut messages: Vec<Value> =
                    serde_json::from_str(raw_messages.get()).map_err(|_| unsupported())?;
                let mut expected = original_calls.iter();
                let mut pending: Option<(String, String)> = None;
                for message in &mut messages {
                    if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut)
                    {
                        if pending.is_some() || calls.len() != 1 {
                            return Err(unsupported());
                        }
                        let original = expected.next().ok_or_else(unsupported)?;
                        let call = &mut calls[0];
                        let alias = call
                            .get("id")
                            .and_then(Value::as_str)
                            .ok_or_else(unsupported)?
                            .to_owned();
                        let arguments = call
                            .pointer("/function/arguments")
                            .and_then(Value::as_str)
                            .ok_or_else(unsupported)?;
                        if call.pointer("/function/name").and_then(Value::as_str)
                            != Some(original.name.as_str())
                            || serde_json::from_str::<Value>(arguments)
                                .map_err(|_| unsupported())?
                                != serde_json::from_str::<Value>(&original.arguments_json)
                                    .map_err(|_| unsupported())?
                        {
                            return Err(unsupported());
                        }
                        call["id"] = Value::String(original.id.clone());
                        pending = Some((alias, original.id.clone()));
                    } else if let Some(alias) = message.get("tool_call_id").and_then(Value::as_str)
                    {
                        let (expected_alias, original) = pending.take().ok_or_else(unsupported)?;
                        if alias != expected_alias {
                            return Err(unsupported());
                        }
                        message["tool_call_id"] = Value::String(original);
                    } else if pending.is_some() {
                        return Err(unsupported());
                    }
                }
                if pending.is_some() || expected.next().is_some() {
                    return Err(unsupported());
                }
                fields.insert(
                    "messages".into(),
                    RawValue::from_string(
                        serde_json::to_string(&messages).map_err(|_| unsupported())?,
                    )
                    .map_err(|_| unsupported())?,
                );
                let encoded = serde_json::to_vec(&fields).map_err(|_| unsupported())?;
                if encoded.len() > MAX_REQUEST_BYTES {
                    return Err(unsupported());
                }
                Bytes::from(encoded)
            } else {
                body
            };
            let reply = client
                .request(parts.method, parts.uri.to_string())
                .headers(parts.headers)
                .body(body)
                .send()
                .await
                .map_err(http_client::Error::instance)?;
            // Do not read a single error-body byte or copy untrusted headers into
            // the Rig error. The numeric status remains available for the ledger.
            if !reply.status().is_success() {
                return Err(http_client::Error::non_success_with_details(
                    reply.status(),
                    HeaderMap::new(),
                    String::new(),
                ));
            }
            let status = reply.status();
            let headers = reply.headers().clone();
            let mut consumed = 0usize;
            let mut call_ids = CallIds::new();
            let stream = reply.bytes_stream().map(move |chunk| {
                let chunk = chunk.map_err(http_client::Error::instance)?;
                consumed = consumed.saturating_add(chunk.len());
                if consumed > MAX_WIRE_BYTES {
                    over_limit.store(true, Ordering::Relaxed);
                    return Err(http_client::Error::instance(std::io::Error::other(
                        "provider body exceeded byte limit",
                    )));
                }
                if !call_ids.push(&chunk) {
                    invalid_wire.store(true, Ordering::Relaxed);
                    return Err(http_client::Error::instance(std::io::Error::other(
                        "invalid provider stream identity",
                    )));
                }
                Ok(chunk)
            });
            let stream: BoxedStream = Box::pin(stream);
            let mut response = Response::builder().status(status);
            *response.headers_mut().ok_or_else(unsupported)? = headers;
            response.body(stream).map_err(http_client::Error::Protocol)
        }
    }
}

// Responses uses flat input items rather than Chat messages. Restore each complete
// function_call/output occurrence, including repeated provider receipt IDs, before send.
#[allow(clippy::result_large_err)] // Rig's HTTP error contains unboxed headers, as at the send boundary.
fn repair_responses_ids(body: &[u8], originals: &[ProposedToolCall]) -> http_client::Result<Bytes> {
    let mut fields: BTreeMap<String, Box<RawValue>> =
        serde_json::from_slice(body).map_err(|_| unsupported())?;
    let raw = fields.remove("input").ok_or_else(unsupported)?;
    let mut input: Vec<Value> = serde_json::from_str(raw.get()).map_err(|_| unsupported())?;
    let mut expected = originals.iter();
    let mut pending: Option<(String, String)> = None;
    for item in &mut input {
        match item.get("type").and_then(Value::as_str) {
            Some("function_call") => {
                if pending.is_some() {
                    return Err(unsupported());
                }
                let original = expected.next().ok_or_else(unsupported)?;
                let alias = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .ok_or_else(unsupported)?
                    .to_owned();
                if item.get("name").and_then(Value::as_str) != Some(original.name.as_str())
                    || serde_json::from_str::<Value>(
                        item.get("arguments")
                            .and_then(Value::as_str)
                            .ok_or_else(unsupported)?,
                    )
                    .map_err(|_| unsupported())?
                        != serde_json::from_str::<Value>(&original.arguments_json)
                            .map_err(|_| unsupported())?
                {
                    return Err(unsupported());
                }
                item["call_id"] = Value::String(original.id.clone());
                pending = Some((alias, original.id.clone()));
            }
            Some("function_call_output") => {
                let (alias, original) = pending.take().ok_or_else(unsupported)?;
                if item.get("call_id").and_then(Value::as_str) != Some(alias.as_str()) {
                    return Err(unsupported());
                }
                item["call_id"] = Value::String(original);
            }
            _ if pending.is_some() => return Err(unsupported()),
            _ => {}
        }
    }
    if pending.is_some() || expected.next().is_some() {
        return Err(unsupported());
    }
    fields.insert(
        "input".into(),
        RawValue::from_string(serde_json::to_string(&input).map_err(|_| unsupported())?)
            .map_err(|_| unsupported())?,
    );
    let body = serde_json::to_vec(&fields).map_err(|_| unsupported())?;
    if body.len() > MAX_REQUEST_BYTES {
        return Err(unsupported());
    }
    Ok(Bytes::from(body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn rejects_wire_over_limit_before_and_after_identity_repair() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}", listener.local_addr().unwrap());
        let mut http = BoundedHttp::new(reqwest::Client::builder().no_proxy().build().unwrap());
        http.original_calls.push(ProposedToolCall {
            id: "i".repeat(128),
            name: "lookup".into(),
            arguments_json: "{}".into(),
        });
        let base = r#"{"messages":[{"tool_calls":[{"id":"x","function":{"name":"lookup","arguments":"{}"}}]},{"tool_call_id":"x"}],"padding":""}"#;
        // First body fails the pre-repair guard; the second fits exactly but
        // the longer original call ID pushes its repaired body over the cap.
        for size in [MAX_REQUEST_BYTES + 1, MAX_REQUEST_BYTES] {
            let body = base.replace(
                "\"padding\":\"\"",
                &format!("\"padding\":\"{}\"", "a".repeat(size - base.len())),
            );
            assert_eq!(body.len(), size);
            let request = Request::builder()
                .method("POST")
                .uri(&uri)
                .body(Bytes::from(body))
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_secs(1), http.send_streaming(request))
                    .await
                    .unwrap()
                    .is_err(),
                "{size}-byte request must be rejected locally"
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(50), listener.accept())
                    .await
                    .is_err(),
                "rejected request must not reach the network"
            );
        }
    }
}
