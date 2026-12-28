//! Artifact previews and explicit review submission. No filesystem or general RPC routes.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use demi_protocol::ids::{AgentId, Timestamp};
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::http::request::Parts;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{HeaderMap, Method, Request, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{sleep, timeout};

use super::Endpoint;
use super::store::{Item, Store, valid_path};

mod annotation;
mod feedback;

const CONNECTIONS: usize = 24;
const READS: usize = 4;
const HEADER_BYTES: usize = 8 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(4);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(12);
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(2);
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

const DENY_POLICY: &str =
    "default-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

type CreatorCheck = dyn Fn(&AgentId) -> bool + Send + Sync;
type Response = hyper::Response<Full<Bytes>>;

struct Viewer {
    endpoint: Endpoint,
    store: Store,
    creator_exists: Box<CreatorCheck>,
    reads: Arc<Semaphore>,
}

pub(super) async fn serve(
    listener: TcpListener,
    endpoint: Endpoint,
    store: Store,
    mut shutdown: watch::Receiver<bool>,
    recipient: std::sync::Weak<crate::daemon::Daemon>,
    creator_exists: impl Fn(&AgentId) -> bool + Send + Sync + 'static,
) {
    if listener.local_addr().ok() != Some(endpoint.bind.into()) {
        return;
    }
    let viewer = Arc::new(Viewer {
        endpoint,
        store,
        creator_exists: Box::new(creator_exists),
        reads: Arc::new(Semaphore::new(READS)),
    });
    let mut builder = http1::Builder::new();
    builder
        .keep_alive(false)
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .max_headers(32)
        .max_header_size(HEADER_BYTES)
        .max_buf_size(HEADER_BYTES);
    let builder = Arc::new(builder);
    let mut active = JoinSet::new();
    while !*shutdown.borrow_and_update() {
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() { break; }
            }
            _ = active.join_next(), if !active.is_empty() => {}
            next = listener.accept(), if active.len() < CONNECTIONS => {
                match next {
                    Ok((stream, _)) => {
                        let viewer = viewer.clone();
                        let recipient = recipient.clone();
                        let service = service_fn(move |request: Request<Incoming>| {
                            let viewer = viewer.clone();
                            let recipient = recipient.clone();
                            async move {
                                let (parts, body) = request.into_parts();
                                let result = if parts.method == Method::POST
                                    && parts.uri.path().starts_with("/feedback/")
                                {
                                    feedback::submit(viewer, recipient, parts, body).await
                                } else {
                                    read_request(viewer, parts).await
                                };
                                Ok::<_, Infallible>(result)
                            }
                        });
                        let builder = builder.clone();
                        active.spawn(async move {
                            // The whole connection, including a slow reader, has one deadline.
                            // Neither errors nor raw request targets are logged.
                            let _ = timeout(CONNECTION_TIMEOUT,
                                builder.serve_connection(TokioIo::new(stream), service)).await;
                        });
                    }
                    Err(_) => sleep(ACCEPT_RETRY).await,
                }
            }
        }
    }
    drop(listener);
    let _ = timeout(SHUTDOWN_DRAIN, async {
        while active.join_next().await.is_some() {}
    })
    .await;
    active.shutdown().await;
}

fn valid_id(s: &str) -> bool {
    // 192-bit Base64url capability without padding.
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn request_headers_valid(headers: &HeaderMap, authority: &str) -> bool {
    let all_hosts = headers.get_all(header::HOST);
    let mut hosts = all_hosts.iter();
    let canonical_host = authority.strip_suffix(":80").unwrap_or(authority);
    if hosts.next().is_none_or(|h| {
        !h.as_bytes().eq_ignore_ascii_case(authority.as_bytes())
            && !h.as_bytes().eq_ignore_ascii_case(canonical_host.as_bytes())
    }) || hosts.next().is_some()
        || headers.contains_key(header::TRANSFER_ENCODING)
        || headers.contains_key(header::EXPECT)
        || headers.contains_key(header::UPGRADE)
        || headers.get_all(header::CONNECTION).iter().any(|h| {
            h.as_bytes()
                .split(|b| *b == b',')
                .any(|part| part.trim_ascii().eq_ignore_ascii_case(b"upgrade"))
        })
    {
        return false;
    }
    let all_lengths = headers.get_all(header::CONTENT_LENGTH);
    let mut lengths = all_lengths.iter();
    lengths.next().is_none_or(|h| h.as_bytes() == b"0") && lengths.next().is_none()
}

async fn read_request(viewer: Arc<Viewer>, request: Parts) -> Response {
    let head = request.method == Method::HEAD;
    let uri = &request.uri;
    let path = uri.path();
    let method = &request.method;
    let allowed = request_headers_valid(&request.headers, &viewer.endpoint.authority)
        && uri.scheme().is_none()
        && uri.authority().is_none()
        && uri.query().is_none()
        // Match the origin-form path as-is, without decoding or normalizing.
        && path.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_')
        });
    if !allowed && (head || method == Method::GET) {
        return not_found(head);
    }
    let Some((route, id, tail)) = path
        .strip_prefix('/')
        .and_then(|p| p.split_once('/'))
        .and_then(|(route, rest)| {
            let (id, tail) = rest.split_once('/')?;
            Some((route, id, tail))
        })
    else {
        return not_found(head);
    };
    // Shape selects the endpoint. Missing/wrong capabilities, editions and
    // resources do not affect the method fallback for a matching shape.
    match (route, tail) {
        ("i", "") => {
            let load = (id == viewer.store.catalog_key()).then_some(read_catalog);
            read(viewer, method, allowed, load).await
        }
        ("r", "") => {
            let load = valid_id(id).then(|| {
                let id = id.to_owned();
                move |viewer: &Viewer, head| annotation::shell(viewer, &id, head)
            });
            read(viewer, method, allowed, load).await
        }
        ("a", "") => {
            let load = valid_id(id).then(|| {
                let id = id.to_owned();
                move |viewer: &Viewer, head| redirect_review(viewer, &id, head)
            });
            read(viewer, method, allowed, load).await
        }
        ("b", path) if !path.is_empty() => {
            let load = (valid_id(id) && valid_path(path)).then(|| {
                let (id, path) = (id.to_owned(), path.to_owned());
                move |viewer: &Viewer, head| read_asset(viewer, &id, &path, head)
            });
            read(viewer, method, allowed, load).await
        }
        ("v", tail) => {
            let Some((edition, path)) = tail.split_once('/').filter(|(_, path)| !path.is_empty())
            else {
                return not_found(head);
            };
            let load = annotation::parse_edition(edition)
                .filter(|_| valid_id(id) && valid_path(path))
                .map(|edition| {
                    let (id, path) = (id.to_owned(), path.to_owned());
                    move |viewer: &Viewer, head| {
                        annotation::resource(viewer, &id, edition, &path, head)
                    }
                });
            read(viewer, method, allowed, load).await
        }
        _ => not_found(head),
    }
}

async fn read(
    viewer: Arc<Viewer>,
    method: &Method,
    allowed: bool,
    load: Option<impl FnOnce(&Viewer, bool) -> Response + Send + 'static>,
) -> Response {
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        // The old method fallback added an automatic header even when
        // request policy returned a 404 before reaching the fallback.
        let (mut reply, allow) = if allowed {
            (
                message(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "Method not allowed.\n",
                    false,
                ),
                "GET, HEAD",
            )
        } else {
            (not_found(false), "GET,HEAD")
        };
        reply
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static(allow));
        return reply;
    }
    let Some(load) = load else {
        return not_found(head);
    };
    // Only accepted connections can wait here, and their overall deadline
    // covers the wait. Keep the permit in the blocking closure even if the
    // socket times out, so disconnects cannot enqueue unbounded SQLite work.
    let Ok(permit) = viewer.reads.clone().acquire_owned().await else {
        return unavailable(head);
    };
    spawn_blocking(move || {
        let _permit = permit;
        load(&viewer, head)
    })
    .await
    .unwrap_or_else(|_| unavailable(head))
}

fn read_catalog(viewer: &Viewer, head: bool) -> Response {
    match viewer.store.list(None) {
        Ok(mut items) => {
            items.retain(|item| valid_id(&item.id) && (viewer.creator_exists)(&item.creator));
            html(catalog(&items), head, catalog_policy())
        }
        Err(_) => unavailable(head),
    }
}

fn redirect_review(viewer: &Viewer, id: &str, head: bool) -> Response {
    match viewer.store.item(id) {
        Ok(Some(item)) if valid_path(&item.entry) && (viewer.creator_exists)(&item.creator) => {
            let mut res = message(StatusCode::TEMPORARY_REDIRECT, "", head);
            res.headers_mut().insert(
                header::LOCATION,
                HeaderValue::try_from(format!("/r/{id}/")).expect("validated capability"),
            );
            res
        }
        Ok(_) => not_found(head),
        Err(_) => unavailable(head),
    }
}

fn read_asset(viewer: &Viewer, id: &str, path: &str, head: bool) -> Response {
    let item = match viewer.store.item(id) {
        Ok(Some(item)) if (viewer.creator_exists)(&item.creator) => item,
        Ok(_) => return not_found(head),
        Err(_) => return unavailable(head),
    };
    match viewer.store.asset(id, path, head) {
        Ok(Some(asset)) if (viewer.creator_exists)(&item.creator) => {
            // Store only writes MIME values from the preview layer. A
            // malformed row cannot inject a header into HTTP chrome.
            let Ok(mime) = HeaderValue::try_from(asset.mime) else {
                return unavailable(head);
            };
            let policy = payload_policy(&viewer.endpoint.url(""), &viewer.bundle_prefix(id));
            response(StatusCode::OK, mime, policy, asset.len, asset.bytes, head)
        }
        Ok(_) => not_found(head),
        Err(_) => unavailable(head),
    }
}

impl Viewer {
    fn bundle_prefix(&self, id: &str) -> String {
        self.endpoint.url(&format!("/b/{id}/"))
    }
}

fn not_found(head: bool) -> Response {
    message(StatusCode::NOT_FOUND, "Not found.\n", head)
}

fn unavailable(head: bool) -> Response {
    message(
        StatusCode::SERVICE_UNAVAILABLE,
        "Viewer unavailable.\n",
        head,
    )
}

fn message(status: StatusCode, text: &str, head: bool) -> Response {
    response(
        status,
        HeaderValue::from_static("text/plain; charset=utf-8"),
        HeaderValue::from_static(DENY_POLICY),
        text.len(),
        text.as_bytes().to_vec(),
        head,
    )
}

fn html(page: String, head: bool, csp: HeaderValue) -> Response {
    response(
        StatusCode::OK,
        HeaderValue::from_static("text/html; charset=utf-8"),
        csp,
        page.len(),
        page.into_bytes(),
        head,
    )
}

fn response(
    status: StatusCode,
    mime: HeaderValue,
    csp: HeaderValue,
    len: usize,
    bytes: Vec<u8>,
    head: bool,
) -> Response {
    let mut response = Response::new(Full::new(if head {
        Bytes::new()
    } else {
        Bytes::from(bytes)
    }));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, mime);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn catalog_policy() -> HeaderValue {
    HeaderValue::try_from(format!(
        "{DENY_POLICY}; style-src 'unsafe-inline'; frame-src 'none'"
    ))
    .expect("fixed catalog policy")
}

fn payload_policy(origin: &str, bundle: &str) -> HeaderValue {
    HeaderValue::try_from(format!(
        "sandbox; default-src 'none'; script-src 'none'; base-uri 'none'; form-action 'none'; \
         connect-src 'none'; object-src 'none'; style-src 'unsafe-inline' {bundle}; \
         img-src {bundle}; frame-ancestors {origin}"
    ))
    .expect("fixed policy and validated bundle source")
}

const STYLE: &str = "
:root{color-scheme:light dark;font-family:system-ui,sans-serif}
*{box-sizing:border-box}body{margin:0}main{max-width:56rem;margin:auto;padding:1rem}
h1{font-size:1.4rem;margin:.5rem 0;overflow-wrap:anywhere}a{color:LinkText}
p{margin:.35rem 0;overflow-wrap:anywhere}ul{padding:0;list-style:none}
li{padding:.8rem 0;border-top:1px solid GrayText}li p{font-size:.9rem}
.eyebrow{font-size:.75rem;letter-spacing:.13em;font-weight:700}";

fn page(title: &str, class: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{}</title><style>{STYLE}</style></head><body class=\"{class}\">",
        escape_html(title),
    )
}

fn catalog(items: &[Item]) -> String {
    let mut out = page("Demi artifact catalog", "catalog");
    out.push_str("<main><p class=\"eyebrow\">DEMI / REVIEW</p><h1>Current artifacts</h1>");
    if items.is_empty() {
        out.push_str("<p>No artifacts have been published.</p>");
    } else {
        out.push_str("<ul>");
        for item in items {
            let _ = write!(
                out,
                "<li><a href=\"/r/{}/\">{}</a><p>{}</p></li>",
                item.id,
                escape_html(&item.title),
                metadata(item)
            );
        }
        out.push_str("</ul>");
    }
    out.push_str("</main></body></html>");
    out
}

fn metadata(item: &Item) -> String {
    format!(
        "Creator: {} · Updated {}",
        escape_html(&item.creator.0),
        crate::util::iso8601(Timestamp(item.updated_at_ms)),
    )
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::preview::{Asset, Prepared};
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    #[test]
    fn host_may_omit_only_the_default_http_port() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1"));
        assert!(request_headers_valid(&headers, "127.0.0.1:80"));
        assert!(!request_headers_valid(&headers, "127.0.0.1:4873"));
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:80"));
        assert!(request_headers_valid(&headers, "127.0.0.1:80"));
        assert!(!request_headers_valid(&headers, "127.0.0.1:4873"));
        headers.insert(header::HOST, HeaderValue::from_static("WorkBox.HOME"));
        assert!(!request_headers_valid(&headers, "127.0.0.1:80"));
        assert!(request_headers_valid(&headers, "workbox.home:80"));
        assert!(!request_headers_valid(&headers, "workbox.home:4873"));
    }

    async fn request(port: u16, headers: &str) -> (String, String) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        stream.write_all(headers.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        timeout(Duration::from_secs(3), stream.read_to_end(&mut bytes))
            .await
            .expect("viewer closes the connection after one response")
            .unwrap();
        let response = String::from_utf8(bytes).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        (headers.to_owned(), body.to_owned())
    }

    #[tokio::test]
    async fn loopback_serves_catalog_shell_and_exact_assets_then_hides_dead_creator() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(&temp.path().join("artifacts")).unwrap();
        let creator = AgentId::from("01ARZ3NDEKTSV4RRFFQ69G5FAV");
        let title = "Release <readiness> & notes";
        let body = "<!doctype html><p>First draft</p>";
        let (item, _) = store
            .publish(
                &creator,
                "review",
                title,
                Prepared {
                    entry: "pages/report.html".into(),
                    files: vec![Asset {
                        path: "pages/report.html".into(),
                        mime: "text/html; charset=utf-8",
                        bytes: body.as_bytes().to_vec(),
                    }],
                    warnings: vec![],
                    review: None,
                },
                crate::artifacts::store::PublishIntent::New,
            )
            .unwrap();
        let catalog = format!("/i/{}/", store.catalog_key());
        let shell = format!("/r/{}/", item.id);
        let alias = format!("/a/{}/", item.id);
        let asset = format!("/b/{}/pages/report.html", item.id);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // Simulate a named origin over loopback without DNS or a LAN bind.
        let authority = format!("workbox.home:{port}");
        let endpoint = Endpoint {
            bind: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            authority: authority.clone(),
        };
        let artifacts = super::super::Artifacts {
            endpoint: Some(endpoint.clone()),
            ..Default::default()
        };
        assert_eq!(
            artifacts.receipt(item.clone(), None).url.unwrap(),
            format!("http://{authority}{shell}")
        );
        let live = Arc::new(AtomicBool::new(true));
        let flag = live.clone();
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(serve(
            listener,
            endpoint,
            store,
            rx,
            std::sync::Weak::new(),
            move |id| id == &creator && flag.load(Ordering::SeqCst),
        ));
        let get = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\n\r\n");

        let (headers, page) = request(port, &get(&catalog)).await;
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(headers.contains("frame-ancestors 'none'"));
        assert!(page.contains(&format!("href=\"{shell}\"")));
        assert!(!page.contains(&alias));
        assert!(!page.contains(&catalog));
        assert!(page.contains("Release &lt;readiness&gt; &amp; notes"));

        let (headers, page) = request(port, &get(&shell)).await;
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(headers.contains("frame-ancestors 'none'"));
        assert!(headers.contains(&format!("frame-src http://{authority}/b/{}/\r\n", item.id)));
        assert!(page.contains(&format!("sandbox=\"\" src=\"{asset}\"")));
        assert!(page.contains("&quot;available&quot;:false"));
        assert!(!page.contains(body));
        assert!(!page.contains(&catalog));

        let (headers, page) = request(port, &get(&alias)).await;
        assert!(headers.starts_with("HTTP/1.1 307"));
        assert!(
            headers
                .lines()
                .any(|line| line.strip_prefix("location: ") == Some(shell.as_str()))
        );
        assert!(page.is_empty());

        let forwarded = format!(
            "GET {asset} HTTP/1.1\r\nHost: WorkBox.HOME:{port}\r\nX-Forwarded-Host: other.home\r\nX-Forwarded-Proto: https\r\n\r\n"
        );
        let (headers, received) = request(port, &forwarded).await;
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(headers.contains("content-security-policy: sandbox;"));
        assert!(headers.contains("script-src 'none'"));
        assert!(headers.contains(&format!("img-src http://{authority}/b/{}/", item.id)));
        assert!(headers.contains(&format!("frame-ancestors http://{authority}")));
        assert!(headers.contains("cache-control: no-store"));
        assert!(headers.contains("referrer-policy: no-referrer"));
        assert!(headers.contains("x-content-type-options: nosniff"));
        assert_eq!(received, body);

        let head = format!("HEAD {asset} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
        let (headers, received) = request(port, &head).await;
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(headers.contains(&format!("content-length: {}", body.len())));
        assert!(headers.contains("content-type: text/html; charset=utf-8"));
        assert!(received.is_empty());

        for path in [
            "/",
            "/i/unknown/",
            &format!("{asset}?view=1"),
            &format!("/b/{}/pages/missing.html", item.id),
        ] {
            let (headers, page) = request(port, &get(path)).await;
            assert!(headers.starts_with("HTTP/1.1 404"));
            assert!(headers.contains("cache-control: no-store"));
            assert_eq!(page, "Not found.\n");
        }
        let post =
            format!("POST {asset} HTTP/1.1\r\nHost: {authority}\r\nContent-Length: 0\r\n\r\n");
        let (headers, page) = request(port, &post).await;
        assert!(headers.starts_with("HTTP/1.1 405"));
        assert!(headers.contains("allow: GET, HEAD"));
        assert_eq!(page, "Method not allowed.\n");
        for extra in [
            format!("Host: {authority}\r\n"),
            "Content-Length: 00\r\n".into(),
            "Transfer-Encoding: chunked\r\n".into(),
            "Expect: 100-continue\r\n".into(),
            "Upgrade: websocket\r\n".into(),
            "Connection: keep-alive, Upgrade\r\n".into(),
        ] {
            // A route candidate receives a generic 404 rather than a 405
            // when request policy rejects it. It never produces a redirect.
            let request_text = format!("POST {alias} HTTP/1.1\r\nHost: {authority}\r\n{extra}\r\n");
            let (headers, page) = request(port, &request_text).await;
            assert!(headers.starts_with("HTTP/1.1 404"), "{extra:?}: {headers}");
            for expected in [
                "content-type: text/plain; charset=utf-8",
                "content-length: 11",
                "cache-control: no-store",
                "referrer-policy: no-referrer",
                "x-content-type-options: nosniff",
            ] {
                assert!(headers.lines().any(|line| line == expected), "{headers}");
            }
            assert!(headers.lines().any(|line| line == "allow: GET,HEAD"));
            assert!(!headers.contains("location:"));
            assert!(!headers.contains(&item.id));
            assert_eq!(page, "Not found.\n");
        }
        let wrong_host = format!(
            "GET {asset} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Forwarded-Host: {authority}\r\n\r\n"
        );
        let (headers, _) = request(port, &wrong_host).await;
        assert!(headers.starts_with("HTTP/1.1 404"));

        live.store(false, Ordering::SeqCst);
        let (headers, page) = request(port, &get(&catalog)).await;
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(page.contains("No artifacts"));
        assert!(!page.contains(&shell));
        for path in [&shell, &alias, &asset] {
            let (headers, _) = request(port, &get(path)).await;
            assert!(headers.starts_with("HTTP/1.1 404"));
        }
        tx.send(true).unwrap();
        timeout(SHUTDOWN_DRAIN, task).await.unwrap().unwrap();
    }
}
