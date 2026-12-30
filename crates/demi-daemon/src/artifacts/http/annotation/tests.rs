use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use demi_protocol::ids::AgentId;
use http_body_util::BodyExt;
use hyper::{HeaderMap, Method, Request};

use super::*;
use crate::artifacts::Endpoint;
use crate::artifacts::http::{DENY_POLICY, READS, read_request};
use crate::artifacts::preview::{Prepared, prepare};
use crate::artifacts::store::{Item, PublishIntent, Store};
use tokio::sync::Semaphore;

const ENTRY: &str = "pages/entry.html";
const ORIGIN: &str = "http://workbox.home";
const TITLE: &str = "Review </textarea><script>not controller</script> & notes";
const STYLE: &[u8] = b"main { display: grid; }";
const RASTER: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";

struct Fixture {
    _temp: tempfile::TempDir,
    store: Store,
    viewer: Arc<Viewer>,
    creator: AgentId,
    live: Arc<AtomicBool>,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(&temp.path().join("artifacts")).unwrap();
        let creator = AgentId::from("01ARZ3NDEKTSV4RRFFQ69G5FAV");
        let live = Arc::new(AtomicBool::new(true));
        let flag = live.clone();
        let expected = creator.clone();
        let viewer = Arc::new(Viewer {
            endpoint: Endpoint {
                bind: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 80),
                authority: "workbox.home:80".to_owned(),
            },
            store: store.clone(),
            creator_exists: Box::new(move |id| *id == expected && flag.load(Ordering::Relaxed)),
            reads: Arc::new(Semaphore::new(READS)),
        });
        Self {
            _temp: temp,
            store,
            viewer,
            creator,
            live,
        }
    }

    fn prepared(label: &str) -> Prepared {
        let html = format!(
            "<link rel=\"stylesheet\" href=\"../layout.css\"><main>\
             <p>{label} &lt;/template&gt; &lt;script&gt;not controller&lt;/script&gt;</p>\
             <figure><img src=\"../photo.png\" alt=\"Sample image\"></figure>\
             <a href=\"other.html\">Other page</a>\
             <script>authored script</script></main>",
        );
        prepare(
            ENTRY,
            vec![
                (ENTRY.into(), html.into_bytes()),
                ("layout.css".into(), STYLE.to_vec()),
                ("photo.png".into(), RASTER.to_vec()),
                ("pages/other.html".into(), b"<p>Other page</p>".to_vec()),
            ],
        )
        .unwrap()
    }

    fn publish(&self, prepared: Prepared) -> Item {
        let current = self
            .store
            .list_publications(Some(&self.creator))
            .unwrap()
            .pop()
            .and_then(|(_, publication)| publication);
        self.store
            .publish(
                &self.creator,
                "example",
                TITLE,
                prepared,
                current.map_or(PublishIntent::New, PublishIntent::Revise),
            )
            .unwrap()
            .0
    }

    async fn request(&self, method: Method, path: &str, host: &str) -> Reply {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host)
            .body(())
            .unwrap();
        // Exercise the same handler as the HTTP/1 listener without a socket.
        let (parts, body) = read_request(self.viewer.clone(), request.into_parts().0)
            .await
            .into_parts();
        assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(parts.headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(parts.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        Reply {
            status: parts.status,
            headers: parts.headers,
            body: body.collect().await.unwrap().to_bytes().to_vec(),
        }
    }

    async fn get(&self, path: &str) -> Reply {
        self.request(Method::GET, path, "workbox.home").await
    }

    async fn check_head(&self, path: &str, get: &Reply) {
        let head = self.request(Method::HEAD, path, "workbox.home:80").await;
        assert_eq!(head.status, get.status);
        assert_eq!(head.headers, get.headers);
        assert_eq!(
            head.headers[header::CONTENT_LENGTH],
            get.body.len().to_string()
        );
        assert!(head.body.is_empty());
    }
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap()
    }

    fn csp(&self) -> &str {
        self.headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
    }
}

#[test]
fn fixed_controller_and_style_sources_are_safe_for_exact_inline_hashes() {
    // The HTML parser never truncates or normalizes a hashed inline source.
    for script in SHELL_SCRIPTS.into_iter().chain([FRAME_SCRIPT]) {
        assert!(!script.trim().is_empty());
        assert!(!script.contains(['\r', '\0']));
        assert!(!script.to_ascii_lowercase().contains("</script"));
        assert!(!script.contains("<!--"));
    }
    assert!(!SHELL_STYLE.trim().is_empty());
    assert!(!SHELL_STYLE.contains(['\r', '\0']));
    assert!(!SHELL_STYLE.to_ascii_lowercase().contains("</style"));
    assert!(frame_page("arbitrary html", "[]", "N_X:entry", 1, ORIGIN).is_none());
    assert_eq!(parse_edition("9223372036854775807"), Some(i64::MAX));
    for invalid in [
        "",
        "0",
        "01",
        "-1",
        "+1",
        "1.0",
        "1e0",
        "9223372036854775808",
    ] {
        assert_eq!(parse_edition(invalid), None, "{invalid}");
    }
}

#[tokio::test]
async fn unified_shell_starts_passive_and_only_embeds_its_exact_opaque_rendition() {
    let fixture = Fixture::new();
    let item = fixture.publish(Fixture::prepared("draft &quot;' &amp;quot; 1349–1408"));
    let id = &item.id;
    let shell_url = format!("/r/{id}/");
    let alias_url = format!("/a/{id}/");
    let passive_url = format!("/b/{id}/{ENTRY}");
    let prefix = format!("/v/{id}/1/");
    let doc_url = format!("{prefix}{ENTRY}");
    let redirect = fixture.get(&alias_url).await;
    assert_eq!(redirect.status, StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(redirect.headers[header::LOCATION], shell_url);
    assert_eq!(redirect.csp(), DENY_POLICY);
    assert!(redirect.body.is_empty());
    fixture.check_head(&alias_url, &redirect).await;

    let passive = fixture.get(&passive_url).await;
    assert_eq!(passive.status, StatusCode::OK);
    assert!(passive.text().contains("href=\"other.html\""));
    assert!(passive.text().contains("href=\"../layout.css\""));
    assert!(!passive.text().contains("data-demi-style"));
    assert!(!passive.text().contains("data-demi-node"));
    assert!(!passive.text().contains("<script"));
    assert!(passive.csp().starts_with("sandbox;"));
    assert!(passive.csp().contains("script-src 'none'"));
    let linked_page = fixture.get(&format!("/b/{id}/pages/other.html")).await;
    assert_eq!(linked_page.status, StatusCode::OK);
    assert!(linked_page.text().contains("<p>Other page</p>"));
    assert_eq!(linked_page.csp(), passive.csp());

    let shell_response = fixture.get(&shell_url).await;
    assert_eq!(shell_response.status, StatusCode::OK);
    assert_eq!(
        shell_response.csp(),
        format!(
            "{DENY_POLICY}; script-src {}; style-src {}; \
             connect-src {ORIGIN}/feedback/{id}/1 {ORIGIN}/feedback/{id}/1/receipt {ORIGIN}/feedback/{id}/1/retry; \
             frame-src {ORIGIN}/b/{id}/ {ORIGIN}{doc_url}",
            *SHELL_HASHES, *STYLE_HASH,
        )
    );
    let source = shell_response.text();
    assert!(source.contains(&format!(
        "<header id=\"review-header\"><h1><bdi>{}</bdi></h1><div id=\"review-controls\"></div></header>",
        escape_html(TITLE)
    )));
    assert!(source.contains(&format!(
        "<main id=\"review-app\"><iframe id=\"read-frame\" title=\"Artifact preview\" sandbox=\"\" src=\"{passive_url}\"></iframe></main>"
    )));
    assert!(!source.contains(&format!("href=\"{alias_url}\"")));
    assert!(!source.contains("<script>not controller</script>"));
    for (script, emitted) in SHELL_SCRIPTS
        .into_iter()
        .zip(source.match_indices("<script>"))
    {
        assert!(source[emitted.0..].starts_with(&format!("<script>{script}</script>")));
        assert!(shell_response.csp().contains(&hash_source(script)));
    }
    assert_eq!(source.matches("<script>").count(), SHELL_SCRIPTS.len());
    assert!(shell_response.csp().contains(&hash_source(SHELL_STYLE)));
    let metadata = source
        .split_once("<textarea id=\"review-data\" hidden>")
        .unwrap()
        .1
        .split_once("</textarea>")
        .unwrap()
        .0;
    assert!(!metadata.contains(id));
    assert!(metadata.contains("&quot;available&quot;:true"));
    assert!(metadata.contains("&quot;edition&quot;:&quot;1&quot;"));
    assert!(metadata.contains("&lt;/textarea&gt;&lt;script&gt;not controller&lt;/script&gt;"));
    fixture.check_head(&shell_url, &shell_response).await;

    let document = fixture.get(&doc_url).await;
    assert_eq!(document.status, StatusCode::OK);
    assert_eq!(
        document.headers[header::CONTENT_TYPE],
        "text/html; charset=utf-8"
    );
    assert!(document.csp().starts_with("sandbox allow-scripts;"));
    assert!(
        document
            .csp()
            .contains(&format!("script-src {};", hash_source(FRAME_SCRIPT)))
    );
    assert!(document.csp().contains(&format!("style-src 'unsafe-inline' {ORIGIN}{prefix}; img-src {ORIGIN}{prefix}; frame-ancestors {ORIGIN}")));
    for deny in [
        "form-action 'none'",
        "connect-src 'none'",
        "object-src 'none'",
        "frame-src 'none'",
    ] {
        assert!(document.csp().contains(deny));
    }
    assert_eq!(
        document.headers["permissions-policy"],
        "clipboard-read=(), clipboard-write=(), fullscreen=()"
    );
    assert!(!document.text().contains("href=\"other.html\""));
    assert!(!document.text().contains("authored script"));
    assert!(document.text().contains("data-demi-node=\"1\""));
    assert!(
        document
            .text()
            .contains("<link rel=\"stylesheet\" data-demi-style=\"../layout.css\">")
    );
    assert!(!document.text().contains("href=\"../layout.css\""));
    assert!(document.text().contains("src=\"../photo.png\""));
    let view = fixture.store.review(id, |_| true).unwrap().unwrap();
    assert!(metadata.contains(&view.notebook));
    let manifest = escape_html(&view.index.unwrap());
    assert!(
        manifest.contains(
            r#"draft \&quot;&#39; &amp;quot; 1349–1408 &lt;/template&gt; &lt;script&gt;"#
        )
    );
    assert!(!manifest.contains(['"', '\'', '<', '>']));
    assert!(document.text().ends_with(&format!(
        "<template data-demi-manifest=\"{manifest}\"></template><script data-page=\"{}:entry\" data-edition=\"1\" data-origin=\"{ORIGIN}\">{FRAME_SCRIPT}</script></body></html>",
        view.notebook,
    )));
    assert!(!document.text().contains(id));
    fixture.check_head(&doc_url, &document).await;

    for (path, mime, bytes) in [
        ("layout.css", "text/css; charset=utf-8", STYLE),
        ("photo.png", "image/png", RASTER),
    ] {
        let url = format!("{prefix}{path}");
        let asset = fixture.get(&url).await;
        assert_eq!(asset.status, StatusCode::OK);
        assert_eq!(asset.headers[header::CONTENT_TYPE], mime);
        assert_eq!(asset.body, bytes);
        assert!(asset.csp().starts_with("sandbox;"));
        assert!(asset.csp().contains("script-src 'none'"));
        assert!(!asset.csp().contains("sha256-"));
        fixture.check_head(&url, &asset).await;
    }

    for invalid in [
        format!("{prefix}pages/other.html"),
        format!("{prefix}pages/missing.html"),
        format!("{prefix}pages/../layout.css"),
        format!("{prefix}pages/%2e%2e/layout.css"),
        format!("{doc_url}?view=1"),
        format!("{shell_url}?view=1"),
        format!("{alias_url}?view=1"),
        format!("/v/{id}/01/{ENTRY}"),
        format!("/v/{id}/2/{ENTRY}"),
        format!("/a/{}/", view.notebook),
        format!("/a/{}/", "0".repeat(32)),
        format!("/r/{}/", view.notebook),
        format!("/v/{}/1/{ENTRY}", view.notebook),
    ] {
        let reply = fixture.get(&invalid).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{invalid}");
        assert_eq!(reply.csp(), DENY_POLICY);
        assert!(!reply.headers.contains_key(header::LOCATION));
        fixture.check_head(&invalid, &reply).await;
    }
    for url in [&shell_url, &alias_url, &doc_url] {
        assert_eq!(
            fixture.request(Method::GET, url, "other.home").await.status,
            StatusCode::NOT_FOUND
        );
        let post = fixture.request(Method::POST, url, "workbox.home").await;
        assert_eq!(post.status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(post.headers[header::ALLOW], "GET, HEAD");
        assert_eq!(post.csp(), DENY_POLICY);
    }
}

#[tokio::test]
async fn method_fallback_checks_path_shape_without_disclosing_lookup_results() {
    let fixture = Fixture::new();
    let item = fixture.publish(Fixture::prepared("draft"));
    let id = &item.id;
    let missing = "0".repeat(32);
    let candidates = [
        "/i/wrong/".into(),
        "/i//".into(),
        "/r/short/".into(),
        "/r//".into(),
        format!("/a/{missing}/"),
        format!("/b/{missing}/{ENTRY}"),
        format!("/b/{id}//{ENTRY}"),
        format!("/b//{ENTRY}"),
        format!("/v/{id}/0/{ENTRY}"),
        format!("/v/{id}/01/{ENTRY}"),
        format!("/v/{id}/2/{ENTRY}"),
        format!("/v/{id}//{ENTRY}"),
        format!("/v//1/{ENTRY}"),
    ];
    let misses = [
        "/".into(),
        "/r/short".into(),
        format!("/r/{id}//"),
        format!("/b/{id}/"),
        format!("/v/{id}/1/"),
        format!("/v/{id}/1"),
        "*".into(),
    ];
    let policy_misses = [
        format!("/a/{id}/?"),
        format!("/v/{id}/1/%70ages/entry.html"),
        format!("{ORIGIN}/r/{id}/"),
    ];
    for (paths, method_fallback, allow) in [
        (
            &candidates[..],
            StatusCode::METHOD_NOT_ALLOWED,
            Some("GET, HEAD"),
        ),
        (&misses[..], StatusCode::NOT_FOUND, None),
        (&policy_misses[..], StatusCode::NOT_FOUND, Some("GET,HEAD")),
    ] {
        for path in paths {
            let get = fixture.get(path).await;
            assert_eq!(get.status, StatusCode::NOT_FOUND, "GET {path}");
            assert_eq!(get.text(), "Not found.\n");
            assert_eq!(get.csp(), DENY_POLICY);
            assert!(!get.headers.contains_key(header::LOCATION));
            assert!(!get.headers.contains_key(header::ALLOW));
            fixture.check_head(path, &get).await;
            for method in [Method::POST, Method::OPTIONS] {
                let reply = fixture.request(method.clone(), path, "workbox.home").await;
                assert_eq!(reply.status, method_fallback, "{method} {path}");
                assert!(!reply.headers.contains_key(header::LOCATION));
                let mut expected = get.headers.clone();
                if let Some(allow) = allow {
                    expected.insert(header::ALLOW, HeaderValue::from_static(allow));
                }
                if method_fallback == StatusCode::METHOD_NOT_ALLOWED {
                    assert_eq!(reply.text(), "Method not allowed.\n");
                    expected.insert(header::CONTENT_LENGTH, HeaderValue::from(reply.body.len()));
                } else {
                    assert_eq!(reply.body, get.body);
                }
                assert_eq!(reply.headers, expected, "{method} {path}");
            }
        }
    }
}

#[tokio::test]
async fn replacing_or_removing_an_entry_never_falls_through_to_current_bundles() {
    let fixture = Fixture::new();
    let item = fixture.publish(Fixture::prepared("first"));
    let id = &item.id;
    let shell_url = format!("/r/{id}/");
    let alias_url = format!("/a/{id}/");
    let first = fixture.store.review(id, |_| true).unwrap().unwrap();
    assert!(
        fixture
            .get(&shell_url)
            .await
            .text()
            .contains(&first.notebook)
    );

    let updated = fixture.publish(Fixture::prepared("second"));
    assert_eq!(&updated.id, id);
    let replacement = fixture.get(&shell_url).await;
    assert!(
        replacement
            .text()
            .contains("&quot;edition&quot;:&quot;2&quot;")
    );
    assert!(replacement.text().contains(&first.notebook));
    assert_eq!(
        fixture.get(&format!("/v/{id}/2/{ENTRY}")).await.status,
        StatusCode::OK
    );
    for stale in [ENTRY, "layout.css", "photo.png"] {
        assert_eq!(
            fixture.get(&format!("/v/{id}/1/{stale}")).await.status,
            StatusCode::NOT_FOUND
        );
    }

    let mut without_review = Fixture::prepared("passive only");
    without_review.review = None;
    fixture.publish(without_review);
    let shell_response = fixture.get(&shell_url).await;
    assert_eq!(shell_response.status, StatusCode::OK);
    assert!(shell_response.text().contains(&first.notebook));
    assert!(
        shell_response
            .text()
            .contains("&quot;available&quot;:false")
    );
    assert!(shell_response.text().contains("&quot;nodes&quot;:[]"));
    assert!(
        shell_response
            .csp()
            .ends_with(&format!("; frame-src {ORIGIN}/b/{id}/"))
    );
    assert!(
        shell_response
            .text()
            .contains(&format!("sandbox=\"\" src=\"/b/{id}/{ENTRY}\""))
    );
    fixture.check_head(&shell_url, &shell_response).await;
    for path in [ENTRY, "layout.css", "photo.png"] {
        assert_eq!(
            fixture.get(&format!("/v/{id}/3/{path}")).await.status,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        fixture.get(&format!("/b/{id}/{ENTRY}")).await.status,
        StatusCode::OK
    );

    // Remove the creator from the registry while an otherwise valid current
    // projection still exists; the read plane must hide documents AND media.
    fixture.publish(Fixture::prepared("fourth"));
    fixture.live.store(false, Ordering::Relaxed);
    for path in [
        &shell_url,
        &alias_url,
        &format!("/b/{id}/{ENTRY}"),
        &format!("/v/{id}/4/{ENTRY}"),
        &format!("/v/{id}/4/layout.css"),
    ] {
        let dead = fixture.get(path).await;
        assert_eq!(dead.status, StatusCode::NOT_FOUND);
        assert_eq!(dead.csp(), DENY_POLICY);
        assert!(!dead.headers.contains_key(header::LOCATION));
        fixture.check_head(path, &dead).await;
    }
}
