//! The viewer's sole mutation. Bind the POST to the current artifact and
//! commit its idempotency receipt before offering anything to the actor.

use std::sync::Weak;

use http_body_util::{BodyExt, Limited};
use serde_json::json;

use super::*;
use crate::daemon::Daemon;

const MAX_BYTES: usize = 64 * 1024;

fn route(parts: &mut Parts, authority: &str) -> Option<(String, i64, usize)> {
    let uri = &parts.uri;
    if parts.method != Method::POST
        || uri.scheme().is_some()
        || uri.authority().is_some()
        || uri.query().is_some()
    {
        return None;
    }
    let (id, edition) = uri.path().strip_prefix("/feedback/")?.split_once('/')?;
    let edition = annotation::parse_edition(edition)?;
    let headers = &mut parts.headers;
    let host = authority.strip_suffix(":80").unwrap_or(authority);
    let origin = format!("http://{host}");
    if !valid_id(id)
        || headers.get_all(header::ORIGIN).iter().count() != 1
        || headers.get(header::ORIGIN)? != origin.as_str()
        || headers.get_all(header::CONTENT_TYPE).iter().count() != 1
        || headers.get(header::CONTENT_TYPE)? != "application/json"
        || headers.contains_key(header::CONTENT_ENCODING)
        || headers.get_all(header::CONTENT_LENGTH).iter().count() != 1
    {
        return None;
    }
    let length = headers.remove(header::CONTENT_LENGTH)?;
    let bytes: usize = length.to_str().ok()?.parse().ok()?;
    if !(1..=MAX_BYTES).contains(&bytes) || !request_headers_valid(headers, authority) {
        return None;
    }
    Some((id.to_owned(), edition, bytes))
}

pub(super) async fn submit(
    viewer: Arc<Viewer>,
    recipient: Weak<Daemon>,
    mut parts: Parts,
    body: Incoming,
) -> Response {
    let Some((id, edition, len)) = route(&mut parts, &viewer.endpoint.authority) else {
        return not_found(false);
    };
    let Ok(body) = Limited::new(body, len).collect().await else {
        return not_found(false);
    };
    let bytes = body.to_bytes();
    if bytes.len() != len {
        return not_found(false);
    }
    let Ok(permit) = viewer.reads.clone().acquire_owned().await else {
        return unavailable(false);
    };
    // Once the whole body has arrived, the browser can disappear. Bound
    // outstanding submissions independently of the HTTP connection lifetime.
    tokio::spawn(async move {
        let _permit = permit;
        let db = viewer.store.clone();
        let source = viewer.clone();
        let saved = spawn_blocking(move || {
            let Some(item) = db.item(&id)? else {
                return Ok(None);
            };
            if !(source.creator_exists)(&item.creator) {
                return Ok(None);
            }
            db.submit_feedback(&id, edition, &bytes)
        })
        .await;
        let mut batch = match saved {
            Ok(Ok(Some(batch))) => batch,
            Ok(Ok(None)) => return message(StatusCode::CONFLICT, "Check the review.\n", false),
            _ => return unavailable(false),
        };
        // Only the transaction that inserted this exact batch gets a prompt.
        if let Some((creator, text)) = batch.prompt {
            let status = match recipient.upgrade() {
                Some(d) if !d.closing() => {
                    crate::server::artifact_feedback(&d, &creator, text).await
                }
                _ => "held",
            };
            let receipt = batch.receipt.clone();
            let db = viewer.store.clone();
            if status != "received"
                && let Ok(Ok(())) =
                    spawn_blocking(move || db.finish_feedback(&receipt, status)).await
            {
                batch.status = status.to_owned();
            }
        }
        let output = json!({"receipt": batch.receipt, "status": batch.status}).to_string();
        response(
            StatusCode::OK,
            HeaderValue::from_static("application/json"),
            HeaderValue::from_static(DENY_POLICY),
            output.len(),
            output.into_bytes(),
            false,
        )
    })
    .await
    .unwrap_or_else(|_| unavailable(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "abcdefghijklmnopqrstuvwx12345678";

    fn request(origin: &str, size: usize) -> Parts {
        Request::post(format!("/feedback/{ID}/3"))
            .header(header::HOST, "workbox.home")
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, size)
            .body(())
            .unwrap()
            .into_parts()
            .0
    }

    #[test]
    fn accepts_only_same_origin_bounded_json_for_an_exact_edition() {
        let check = |mut p| route(&mut p, "workbox.home:80");
        let origin = "http://workbox.home";
        assert_eq!(check(request(origin, 8)), Some((ID.to_owned(), 3, 8)));
        assert!(check(request("null", 8)).is_none());
        assert!(check(request("http://other.home", 8)).is_none());
        assert!(check(request(origin, MAX_BYTES + 1)).is_none());
        let mut duplicate = request(origin, 8);
        duplicate
            .headers
            .append(header::ORIGIN, HeaderValue::from_static(origin));
        assert!(check(duplicate).is_none());
        let mut stale = request(origin, 8);
        stale.uri = format!("/feedback/{ID}/03").parse().unwrap();
        assert!(check(stale).is_none());
    }
}
