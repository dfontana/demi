//! The viewer's sole mutation. Offer only a new submission or a claimed
//! retry for the current edition, after committing its receipt attempt.

use std::sync::Weak;

use http_body_util::{BodyExt, Limited};
use serde_json::json;

use super::*;
use crate::artifacts::store::{Feedback, FeedbackRequest};
use crate::daemon::Daemon;

const MAX_BYTES: usize = 64 * 1024;
pub(super) const RETRY_PATH: &str = "retry";
pub(super) const RECEIPT_PATH: &str = "receipt";
const RETRY_HEADER: &str = "x-demi-feedback-retry";
const RECEIPT_HEADER: &str = "x-demi-feedback-receipt";

struct Route {
    id: String,
    edition: i64,
    len: usize,
    request: FeedbackRequest,
}

fn route(parts: &mut Parts, authority: &str) -> Option<Route> {
    let uri = &parts.uri;
    if parts.method != Method::POST
        || uri.scheme().is_some()
        || uri.authority().is_some()
        || uri.query().is_some()
    {
        return None;
    }
    let (id, tail) = uri.path().strip_prefix("/feedback/")?.split_once('/')?;
    // The edition-only path is Submit. A cached shell's Check or Retry
    // must fail closed on older daemons that ignore the command headers.
    let (edition, operation) = tail
        .split_once('/')
        .map_or((tail, None), |(edition, suffix)| (edition, Some(suffix)));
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
    let request = match (
        operation,
        headers.get_all(RETRY_HEADER).iter().count(),
        headers.get_all(RECEIPT_HEADER).iter().count(),
    ) {
        (None, 0, 0) => FeedbackRequest::Submit,
        (Some(RECEIPT_PATH), 0, 1) => {
            let receipt = headers.get(RECEIPT_HEADER)?.to_str().ok()?;
            if !valid_id(receipt) {
                return None;
            }
            FeedbackRequest::Check(receipt.to_owned())
        }
        (Some(RETRY_PATH), 1, 0) => {
            let (receipt, attempt) = headers.get(RETRY_HEADER)?.to_str().ok()?.split_once(':')?;
            if !valid_id(receipt)
                || !attempt.bytes().all(|b| b.is_ascii_digit())
                || (attempt.len() > 1 && attempt.starts_with('0'))
            {
                return None;
            }
            FeedbackRequest::Retry {
                receipt: receipt.to_owned(),
                attempt: attempt.parse().ok()?,
            }
        }
        _ => return None,
    };
    Some(Route {
        id: id.to_owned(),
        edition,
        len: bytes,
        request,
    })
}

fn receipt_body(batch: &Feedback) -> String {
    let mut output = json!({"receipt": batch.receipt, "status": batch.status});
    if batch.status == "held" && batch.attempt != 0 {
        output["attempt"] = json!(batch.attempt);
    }
    output.to_string()
}

pub(super) async fn submit(
    viewer: Arc<Viewer>,
    recipient: Weak<Daemon>,
    mut parts: Parts,
    body: Incoming,
) -> Response {
    let Some(Route {
        id,
        edition,
        len,
        request,
    }) = route(&mut parts, &viewer.endpoint.authority)
    else {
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
            db.submit_feedback(&id, edition, &bytes, request)
        })
        .await;
        let mut batch = match saved {
            Ok(Ok(Some(batch))) => batch,
            Ok(Ok(None)) => return message(StatusCode::CONFLICT, "Check the review.\n", false),
            _ => return unavailable(false),
        };
        // Only the transaction that created or claimed this exact attempt
        // gets a prompt. A read-only check can never offer work.
        if let Some((creator, text)) = batch.prompt.take() {
            let status = match recipient.upgrade() {
                Some(d) if !d.closing() => {
                    crate::server::artifact_feedback(&d, &creator, text, batch.revision.take())
                        .await
                }
                _ => "held",
            };
            let receipt = batch.receipt.clone();
            let attempt = batch.attempt;
            let db = viewer.store.clone();
            if status != "received"
                && let Ok(Ok(true)) =
                    spawn_blocking(move || db.finish_feedback(&receipt, attempt, status)).await
            {
                batch.status = status.to_owned();
            }
        }
        let output = receipt_body(&batch);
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
    const RECEIPT: &str = "12345678abcdefghijklmnopqrstuvwx";
    const ORIGIN: &str = "http://workbox.home";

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
        let parsed = check(request(ORIGIN, 8)).unwrap();
        assert_eq!((parsed.id.as_str(), parsed.edition, parsed.len), (ID, 3, 8));
        assert!(matches!(parsed.request, FeedbackRequest::Submit));
        assert!(check(request("null", 8)).is_none());
        assert!(check(request("http://other.home", 8)).is_none());
        assert!(check(request(ORIGIN, MAX_BYTES + 1)).is_none());
        let mut duplicate = request(ORIGIN, 8);
        duplicate
            .headers
            .append(header::ORIGIN, HeaderValue::from_static(ORIGIN));
        assert!(check(duplicate).is_none());
        let mut stale = request(ORIGIN, 8);
        stale.uri = format!("/feedback/{ID}/03").parse().unwrap();
        assert!(check(stale).is_none());
    }

    fn command(suffix: &str, name: &'static str, value: &str) -> Parts {
        let mut parts = request(ORIGIN, 8);
        parts.uri = format!("/feedback/{ID}/3{suffix}").parse().unwrap();
        parts
            .headers
            .append(name, HeaderValue::from_str(value).unwrap());
        parts
    }

    #[test]
    fn retry_and_check_require_exact_mutually_exclusive_singleton_headers() {
        let retry = |value| command("/retry", RETRY_HEADER, value);
        let receipt = |value| command("/receipt", RECEIPT_HEADER, value);
        let check = |mut p| route(&mut p, "workbox.home:80").map(|p| p.request);
        for attempt in [0, 18, u32::MAX] {
            assert!(matches!(
                check(command("/retry", RETRY_HEADER, &format!("{RECEIPT}:{attempt}"))),
                Some(FeedbackRequest::Retry { receipt, attempt: parsed })
                    if receipt == RECEIPT && parsed == attempt
            ));
        }
        for attempt in [
            "",
            "00",
            "+1",
            "-1",
            " 1",
            "1 ",
            "4294967296",
            "1:2",
            "0,1",
            "1.0",
        ] {
            assert!(
                check(command(
                    "/retry",
                    RETRY_HEADER,
                    &format!("{RECEIPT}:{attempt}")
                ))
                .is_none()
            );
        }
        for value in [RECEIPT, "bad:1"] {
            assert!(check(retry(value)).is_none());
        }
        assert!(matches!(
            check(receipt(RECEIPT)),
            Some(FeedbackRequest::Check(receipt)) if receipt == RECEIPT
        ));
        assert!(
            check(command(
                "/receipt",
                RECEIPT_HEADER,
                &format!("{RECEIPT}, {RECEIPT}")
            ))
            .is_none()
        );
        let retry_value = format!("{RECEIPT}:0");
        for (mut parts, second, value) in [
            (receipt(RECEIPT), RECEIPT_HEADER, RECEIPT),
            (receipt(RECEIPT), RETRY_HEADER, retry_value.as_str()),
            (
                command("/retry", RETRY_HEADER, &retry_value),
                RETRY_HEADER,
                retry_value.as_str(),
            ),
        ] {
            parts
                .headers
                .append(second, HeaderValue::from_str(value).unwrap());
            assert!(check(parts).is_none());
        }
    }

    #[test]
    fn receipt_and_retry_paths_cannot_fall_through_to_submit_even_on_rollback() {
        // The older viewer gave the whole suffix after the first slash to
        // its exact edition parser, ignoring our new command headers.
        let legacy_edition = |parts: &Parts| {
            let (_, tail) = parts
                .uri
                .path()
                .strip_prefix("/feedback/")?
                .split_once('/')?;
            annotation::parse_edition(tail)
        };
        assert_eq!(legacy_edition(&request(ORIGIN, 8)), Some(3));
        let retry_value = format!("{RECEIPT}:0");
        for (suffix, other, name, value) in [
            ("/receipt", "/retry", RECEIPT_HEADER, RECEIPT),
            ("/retry", "/receipt", RETRY_HEADER, retry_value.as_str()),
        ] {
            let mut parts = command(suffix, name, value);
            assert_eq!(legacy_edition(&parts), None);
            assert!(route(&mut parts, "workbox.home:80").is_some());
            for wrong in [
                "",
                "/",
                other,
                &format!("{suffix}/"),
                &format!("{suffix}?q=1"),
            ] {
                assert!(route(&mut command(wrong, name, value), "workbox.home:80").is_none());
            }
            let mut stripped = command(suffix, name, value);
            stripped.headers.remove(name);
            assert!(route(&mut stripped, "workbox.home:80").is_none());
        }
    }

    #[test]
    fn only_nonzero_held_attempts_appear_on_the_wire() {
        for (status, attempt) in [("held", 0), ("held", 4), ("received", 4), ("accepted", 4)] {
            let body = receipt_body(&Feedback {
                receipt: RECEIPT.to_owned(),
                status: status.to_owned(),
                attempt,
                prompt: None,
                revision: None,
            });
            let payload: serde_json::Value = serde_json::from_str(&body).unwrap();
            let expected = if (status, attempt) == ("held", 4) {
                json!({"receipt": RECEIPT, "status": "held", "attempt": 4})
            } else {
                json!({"receipt": RECEIPT, "status": status})
            };
            assert_eq!(payload, expected);
        }
    }
}
