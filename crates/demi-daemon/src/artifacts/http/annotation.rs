//! The review shell: an initial passive preview and a separate opaque rendition
//! for comment mode. Neither route changes the policy of bundle members.

use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};

use axum::extract::{Path, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::super::store::{ReviewResource, ReviewView, valid_path};
use super::{
    DENY_POLICY, Lookup, Viewer, escape_html, html, lookup, not_found, payload_policy, response,
    unavailable, valid_id,
};

const SHELL_SCRIPTS: [&str; 3] = [
    include_str!("../ui/notebook.js"),
    include_str!("../ui/channel.js"),
    include_str!("../ui/shell.js"),
];
const SHELL_STYLE: &str = include_str!("../ui/shell.css");
const FRAME_SCRIPT: &str = include_str!("../ui/frame.js");
static SHELL_HASHES: LazyLock<String> = LazyLock::new(|| SHELL_SCRIPTS.map(hash_source).join(" "));
static STYLE_HASH: LazyLock<String> = LazyLock::new(|| hash_source(SHELL_STYLE));
static FRAME_HASH: LazyLock<String> = LazyLock::new(|| hash_source(FRAME_SCRIPT));

fn hash_source(source: &str) -> String {
    format!("'sha256-{}'", STANDARD.encode(Sha256::digest(source)))
}

pub(super) async fn read_resource(
    State(viewer): State<Arc<Viewer>>,
    method: Method,
    Path((id, edition, path)): Path<(String, String, String)>,
) -> Response {
    let head = method == Method::HEAD;
    if !valid_id(&id) || !valid_path(&path) {
        return not_found(head);
    }
    let Some(edition) = parse_edition(&edition) else {
        return not_found(head);
    };
    lookup(viewer, Lookup::Rendition(id, edition, path), head).await
}

fn parse_edition(edition: &str) -> Option<i64> {
    // No signs, zero, leading zeroes or aliases of the canonical decimal path.
    if edition.is_empty()
        || edition.len() > 19
        || edition.starts_with('0')
        || !edition.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    edition.parse().ok()
}

fn browser_origin(viewer: &Viewer) -> String {
    let authority = &viewer.endpoint.authority;
    // postMessage compares against the browser's serialized origin, where
    // the HTTP default port is not present even when explicitly configured.
    format!(
        "http://{}",
        authority.strip_suffix(":80").unwrap_or(authority)
    )
}

#[derive(Serialize)]
struct ShellData<'a> {
    v: u8,
    page: &'a str,
    edition: String,
    notebook: &'a str,
    title: &'a str,
    creator: &'a str,
    key: &'a str,
    nodes: Vec<Value>,
    available: bool,
}

pub(super) fn shell(viewer: &Viewer, id: &str, head: bool) -> Response {
    let view = match viewer
        .store
        .review(id, |creator| (viewer.creator_exists)(creator))
    {
        Ok(Some(view)) if valid_path(&view.item.entry) => view,
        Ok(_) => return not_found(head),
        Err(_) => return unavailable(head),
    };
    let Ok((data, available)) = shell_data(&view) else {
        return unavailable(head);
    };
    let origin = browser_origin(viewer);
    // Passive links may navigate within this exact bundle. Comment mode
    // instead embeds just the current versioned entry, not a /v/ prefix.
    let mut frame_src = format!("{origin}/b/{id}/");
    if available {
        let _ = write!(
            frame_src,
            " {origin}/v/{id}/{}/{}",
            view.edition, view.item.entry,
        );
    }
    let csp = HeaderValue::try_from(format!(
        "{DENY_POLICY}; script-src {}; style-src {}; frame-src {frame_src}",
        *SHELL_HASHES, *STYLE_HASH,
    ))
    .expect("validated annotation URL and fixed policy");
    html(shell_page(&view, &data, id), head, csp)
}

fn shell_data(view: &ReviewView) -> serde_json::Result<(String, bool)> {
    let available = view.index.is_some();
    let nodes = view
        .index
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    let data = serde_json::to_string(&ShellData {
        v: 1,
        page: &view.item.entry,
        edition: view.edition.to_string(),
        notebook: &view.notebook,
        title: &view.item.title,
        creator: &view.item.creator.0,
        key: &view.item.key,
        nodes,
        available,
    })?;
    Ok((data, available))
}

fn shell_page(view: &ReviewView, data: &str, id: &str) -> String {
    let title = escape_html(&view.item.title);
    let entry = escape_html(&view.item.entry);
    let data = escape_html(data);
    let mut out = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Demi · Review — {title}</title><style>{SHELL_STYLE}</style></head><body>\
         <header id=\"review-header\"><h1><bdi>{title}</bdi></h1><div id=\"review-controls\"></div></header>\
         <textarea id=\"review-data\" hidden>{data}</textarea><main id=\"review-app\">\
         <iframe id=\"read-frame\" title=\"Artifact preview\" sandbox=\"\" src=\"/b/{id}/{entry}\"></iframe></main>",
    );
    for script in SHELL_SCRIPTS {
        let _ = write!(out, "<script>{script}</script>");
    }
    out.push_str("</body></html>");
    out
}

pub(super) fn resource(
    viewer: &Viewer,
    id: &str,
    edition: i64,
    path: &str,
    head: bool,
) -> Response {
    let content = match viewer
        .store
        .review_resource(id, edition, path, head, |creator| {
            (viewer.creator_exists)(creator)
        }) {
        Ok(Some(content)) => content,
        Ok(None) => return not_found(head),
        Err(_) => return unavailable(head),
    };
    let origin = browser_origin(viewer);
    let prefix = format!("{origin}/v/{id}/{edition}/");
    match content {
        ReviewResource::Document {
            html: document,
            index,
            notebook,
        } => {
            let page_id = format!("{notebook}:entry");
            let Some(page) = frame_page(&document, &index, &page_id, edition, &origin) else {
                return unavailable(head);
            };
            let csp = HeaderValue::try_from(format!(
                "sandbox allow-scripts; default-src 'none'; script-src {}; base-uri 'none'; \
                 form-action 'none'; connect-src 'none'; object-src 'none'; frame-src 'none'; \
                 style-src 'unsafe-inline' {prefix}; img-src {prefix}; frame-ancestors {origin}",
                *FRAME_HASH,
            ))
            .expect("validated rendition URL and fixed policy");
            let mut res = html(page, head, csp);
            res.headers_mut().insert(
                header::HeaderName::from_static("permissions-policy"),
                HeaderValue::from_static("clipboard-read=(), clipboard-write=(), fullscreen=()"),
            );
            res
        }
        ReviewResource::Asset(asset) => {
            // No document MIME or sandbox relaxation even if storage hands
            // back an unexpected row at a valid, versioned path.
            let mime = match asset.mime.as_str() {
                "text/css; charset=utf-8" => "text/css; charset=utf-8",
                "image/png" => "image/png",
                "image/jpeg" => "image/jpeg",
                "image/webp" => "image/webp",
                _ => return not_found(head),
            };
            response(
                StatusCode::OK,
                HeaderValue::from_static(mime),
                payload_policy(&origin, &prefix),
                asset.len,
                asset.bytes,
                head,
            )
        }
    }
}

fn frame_page(
    document: &str,
    index: &str,
    page_id: &str,
    edition: i64,
    origin: &str,
) -> Option<String> {
    // The audited projection serializer supplies this exact document end.
    // Insert inside its body, not in any text/attribute from the artifact.
    const END: &str = "</body></html>";
    let body = document.trim_ascii_end().strip_suffix(END)?;
    let page = escape_html(page_id);
    let index = escape_html(index);
    let origin = escape_html(origin);
    Some(format!(
        "{body}<template data-demi-manifest>{index}</template>\
         <script data-page=\"{page}\" data-edition=\"{edition}\" data-origin=\"{origin}\">{FRAME_SCRIPT}</script>{END}",
    ))
}

#[cfg(test)]
mod tests;
