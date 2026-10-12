//! A byte budget at the HTTP boundary, before Rig's SSE framer or error-body reader.
//! This adapter uses reqwest for HTTP and Rig for OpenAI wire framing/decoding.
use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use bytes::Bytes;
use futures_util::StreamExt;
use rig_http::http_client::{
    self, BoxedStream, HeaderMap, HttpClientExt, LazyBody, MultipartForm, Request, Response,
    StreamingResponse, framing::SseFramer,
};
use rig_reqwest::reqwest;

// Includes SSE framing, heartbeats, reasoning and all provider bytes, not just
// the decoded text deltas. The response is never collected to determine its size.
const MAX_WIRE_BYTES: usize = 128 * 1024;

#[derive(Clone)]
pub(crate) struct BoundedHttp {
    client: reqwest::Client,
    over_limit: Arc<AtomicBool>,
    invalid_wire: Arc<AtomicBool>,
}

impl BoundedHttp {
    pub(crate) fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            over_limit: Arc::new(AtomicBool::new(false)),
            invalid_wire: Arc::new(AtomicBool::new(false)),
        }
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

    fn push(&mut self, chunk: &[u8]) -> bool {
        for event in self.framer.push(chunk) {
            if event.data.trim() == "[DONE]" {
                if self.by_index.values().any(Option::is_none) {
                    return false;
                }
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&event.data) else {
                return false;
            };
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
        async move {
            let (parts, body) = req.into_parts();
            let reply = client
                .request(parts.method, parts.uri.to_string())
                .headers(parts.headers)
                .body(body.into())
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
