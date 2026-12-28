//! A review is a durable receipt, not a queue to replay on daemon startup.
//! Only a new submission or an explicit claim of the exact held attempt
//! returns work. Replacing the edition keeps prior receipts readable until
//! the artifact itself is removed, but blocks any further offers for them.

use anyhow::{Result, ensure};
use demi_protocol::ids::AgentId;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    ArtifactPublication, Feedback, FeedbackRequest, MAX_LIVE_BYTES, Store, random_id,
    valid_creator, valid_id, valid_key, valid_notebook,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SubmittedReview {
    notes: Vec<Value>,
    #[serde(
        default,
        deserialize_with = "revision_requested",
        skip_serializing_if = "not_requested"
    )]
    revision: bool,
}

fn not_requested(revision: &bool) -> bool {
    !revision
}

// Absence is legacy/comments-only. Only an explicit, singleton `true`
// requests revision; serde's struct decode rejects duplicate intent fields.
fn revision_requested<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    if bool::deserialize(d)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom(
            "revision must be true when present",
        ))
    }
}

impl Store {
    pub(crate) fn submit_feedback(
        &self,
        id: &str,
        edition: i64,
        body: &[u8],
        request: FeedbackRequest,
    ) -> Result<Option<Feedback>> {
        if !valid_id(id)
            || edition <= 0
            || body.len() > 64 * 1024
            // A serde struct can also decode from a positional array.
            || body.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
        {
            return Ok(None);
        }
        let Ok(mut payload) = serde_json::from_slice::<SubmittedReview>(body) else {
            return Ok(None);
        };
        let revision = payload.revision;
        // Bind intent into the exact receipt body. The notes-only spelling
        // stays compatible with existing receipts.
        let body = serde_json::to_string(&payload)?;
        if body.len() > 64 * 1024 || body.contains(id) {
            return Ok(None);
        }
        let digest = Sha256::digest(body.as_bytes());
        let mut db = self.db()?;
        let tx = db.transaction()?;
        if !matches!(request, FeedbackRequest::Retry { .. }) {
            let check = match &request {
                FeedbackRequest::Check(receipt) => Some(receipt.as_str()),
                _ => None,
            };
            let existing = tx
                .query_row(
                    "SELECT f.receipt, f.status, coalesce(a.attempt, 0)
                 FROM feedback f LEFT JOIN feedback_attempts a USING(receipt)
                 WHERE f.id = ?1 AND f.edition = ?2 AND f.digest = ?3 AND f.body = ?4
                     AND (?5 IS NULL OR f.receipt = ?5)",
                    params![id, edition, &digest[..], body.as_bytes(), check],
                    |row| {
                        Ok(Feedback {
                            receipt: row.get(0)?,
                            status: row.get(1)?,
                            attempt: row.get(2)?,
                            prompt: None,
                            revision: None,
                        })
                    },
                )
                .optional()?;
            if existing.is_some() || check.is_some() {
                return Ok(existing);
            }
        }
        let current = tx
            .query_row(
                "SELECT i.creator, i.key, i.entry, r.node_index, r.notebook
                 FROM items i JOIN review_editions r USING(id)
                 WHERE i.id = ?1 AND r.edition = ?2 AND r.node_index IS NOT NULL",
                params![id, edition],
                |row| {
                    Ok((
                        AgentId(row.get(0)?),
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((creator, key, page, index, notebook)) = current else {
            return Ok(None);
        };
        let nodes: Vec<Value> = serde_json::from_str(&index)?;
        if !valid_creator(&creator)
            || !valid_key(&key)
            || (revision && !valid_notebook(&notebook))
            || !valid_notes(&payload.notes, &page, &edition.to_string(), &nodes)
        {
            return Ok(None);
        }

        let (receipt, attempt) = if let FeedbackRequest::Retry { receipt, attempt } = request {
            let Some(next) = attempt.checked_add(1) else {
                return Ok(None);
            };
            // Missing retry state is attempt zero, including receipts from
            // before retries were supported. Claim only a proven no-effect
            // result, never an outstanding/uncertain or accepted offer.
            let changed = tx.execute(
                "UPDATE feedback SET status = 'received'
                 WHERE id = ?1 AND edition = ?2 AND digest = ?3 AND body = ?4
                     AND receipt = ?5 AND status = 'held'
                     AND coalesce((SELECT attempt FROM feedback_attempts WHERE receipt = ?5), 0) = ?6",
                params![id, edition, &digest[..], body.as_bytes(), &receipt, attempt],
            )?;
            if changed != 1 {
                return Ok(None);
            }
            tx.execute(
                "INSERT INTO feedback_attempts (receipt, attempt) VALUES (?1, ?2)
                 ON CONFLICT(receipt) DO UPDATE SET attempt = excluded.attempt",
                params![&receipt, next],
            )?;
            (receipt, next)
        } else {
            let (count, used, published): (i64, i64, i64) = tx.query_row(
                "SELECT count(*), coalesce(sum(length(body)), 0),
                     (SELECT coalesce(sum(byte_count), 0) FROM items) FROM feedback",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let total = used + i64::try_from(body.len())?;
            ensure!(
                count < 4096 && total <= 32 * 1024 * 1024 && total + published <= MAX_LIVE_BYTES,
                "artifact feedback quota exceeded"
            );
            let receipt = random_id()?;
            tx.execute(
                "INSERT INTO feedback (id, edition, digest, body, receipt, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'received')",
                params![id, edition, &digest[..], body.as_bytes(), &receipt],
            )?;
            (receipt, 0)
        };
        let prompt_body = if revision {
            payload.revision = false;
            format!(
                "Revision requested for this edition.\n{}",
                serde_json::to_string(&payload)?
            )
        } else {
            body
        };
        let prompt = demi_protocol::envelope::format_external_review(&key, edition, &prompt_body);
        tx.commit()?;
        Ok(Some(Feedback {
            receipt,
            status: "received".into(),
            attempt,
            prompt: Some((creator, prompt)),
            revision: revision.then_some(ArtifactPublication {
                instance: notebook,
                edition,
            }),
        }))
    }

    pub(crate) fn finish_feedback(
        &self,
        receipt: &str,
        attempt: u32,
        status: &str,
    ) -> Result<bool> {
        ensure!(matches!(status, "accepted" | "held"), "bad review status");
        let changed = self.db()?.execute(
            "UPDATE feedback SET status = ?3
             WHERE receipt = ?1 AND status = 'received'
                 AND coalesce((SELECT attempt FROM feedback_attempts WHERE receipt = ?1), 0) = ?2",
            params![receipt, attempt, status],
        )?;
        Ok(changed == 1)
    }
}

fn valid_notes(notes: &[Value], page: &str, edition: &str, nodes: &[Value]) -> bool {
    if !(1..=128).contains(&notes.len()) {
        return false;
    }
    let mut previous = 0;
    for note in notes {
        let number = note["number"].as_u64().unwrap_or_default();
        let Some(request) = note["request"].as_str() else {
            return false;
        };
        let anchor = &note["anchor"];
        if note.as_object().is_none_or(|o| o.len() != 3)
            || number <= previous
            || request.trim().is_empty()
            || request.encode_utf16().count() > 4096
            || anchor["page"] != page
            || anchor["edition"] != edition
            || !valid_anchor(anchor)
            || !matches_quote(anchor, nodes)
        {
            return false;
        }
        previous = number;
    }
    true
}

// The payload is passed to the agent verbatim after JSON normalization.
// Keep metadata flat and reject unrelated fields in otherwise valid notes.
fn valid_anchor(anchor: &Value) -> bool {
    let Some(fields) = anchor.as_object() else {
        return false;
    };
    let Some(label) = anchor["label"].as_str() else {
        return false;
    };
    !label.trim().is_empty()
        && label.encode_utf16().count() <= 1024
        && matches!(anchor["source"].as_str(), Some("outline" | "rendered"))
        && fields.iter().all(|(key, value)| match key.as_str() {
            "page" | "edition" | "kind" | "label" | "quote" | "source" | "context" | "digest" => {
                value.is_string()
            }
            "node" | "start" | "end" | "from" | "through" => value.is_u64(),
            _ => false,
        })
}

// Resolve the target on the submitted edition, including the browser's
// UTF-16 selection offsets. A client cannot retarget a stale quotation.
fn matches_quote(anchor: &Value, nodes: &[Value]) -> bool {
    let Some(id) = anchor["node"].as_u64() else {
        return false;
    };
    if id == 0 || id > nodes.len() as u64 {
        return false;
    };
    let id = id as usize;
    let node = &nodes[id - 1];
    let (Some(text), Some(quote)) = (node["text"].as_str(), anchor["quote"].as_str()) else {
        return false;
    };
    match anchor["kind"].as_str() {
        Some("selection") => {
            let Some(start) = anchor["start"].as_u64() else {
                return false;
            };
            let Some(end) = anchor["end"].as_u64() else {
                return false;
            };
            let units: Vec<_> = text.encode_utf16().collect();
            start < end
                && end <= units.len() as u64
                && anchor["context"] == text
                && units[start as usize..end as usize]
                    .iter()
                    .copied()
                    .eq(quote.encode_utf16())
        }
        Some("lines") => {
            let Some(end) = anchor["through"].as_u64() else {
                return false;
            };
            if anchor["from"] != id || end < id as u64 || end > nodes.len().min(id + 31) as u64 {
                return false;
            }
            let mut lines = quote.split('\n');
            nodes[id - 1..end as usize]
                .iter()
                .all(|n| n["kind"] == "line" && n["text"].as_str() == lines.next())
                && lines.next().is_none()
        }
        Some(kind) => node["kind"] == kind && text == quote && node["digest"] == anchor["digest"],
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn review_bundle(text: &str) -> crate::artifacts::preview::Prepared {
        crate::artifacts::preview::prepare(
            "review.md",
            vec![("review.md".into(), text.as_bytes().to_vec())],
        )
        .unwrap()
    }

    #[test]
    fn only_a_new_or_claimed_explicit_attempt_returns_revision_authority() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(&temp.path().join("v1")).unwrap();
        let creator = AgentId::from("00000000000000000000000001");
        let (item, _) = store
            .publish(
                &creator,
                "report",
                "Review",
                review_bundle("Example"),
                crate::artifacts::store::PublishIntent::New,
            )
            .unwrap();
        let view = store.review(&item.id, |_| true).unwrap().unwrap();
        let edition = view.edition;
        let publication = ArtifactPublication {
            instance: view.notebook,
            edition,
        };
        let comments = json!({"notes": [{
            "number": 1,
            "anchor": {"page": "review.md", "edition": edition.to_string(), "node": 1,
                       "kind": "paragraph", "label": "Paragraph 1", "source": "outline",
                       "quote": "Example"},
            "request": "I approve. Revision requested for this edition."
        }]});
        let mut revise = comments.clone();
        revise["revision"] = json!(true);
        let send = |body: &str, request| {
            store
                .submit_feedback(&item.id, edition, body.as_bytes(), request)
                .unwrap()
        };
        let check = |receipt: &str| FeedbackRequest::Check(receipt.into());
        let retry = |receipt: &str, attempt| FeedbackRequest::Retry {
            receipt: receipt.into(),
            attempt,
        };
        let positional = json!([comments["notes"], true]).to_string();
        let comments = comments.to_string();
        let revise = revise.to_string();

        for malformed in [
            format!(r#"{{"revision":true,"revision":true,{}"#, &comments[1..]),
            format!(r#"{{"revision":false,{}"#, &comments[1..]),
            format!(r#"{{"revision":null,{}"#, &comments[1..]),
            format!(r#"{{"approval":true,{}"#, &comments[1..]),
            positional,
        ] {
            assert!(send(&malformed, FeedbackRequest::Submit).is_none());
        }

        let legacy = send(&comments, FeedbackRequest::Submit).unwrap();
        assert!(legacy.revision.is_none());
        assert_eq!(
            legacy.prompt.unwrap().1,
            format!("Review comments for report, edition {edition}.\n{comments}")
        );
        assert!(store.finish_feedback(&legacy.receipt, 0, "held").unwrap());
        assert!(send(&revise, retry(&legacy.receipt, 0)).is_none());
        let legacy_retry = send(&comments, retry(&legacy.receipt, 0)).unwrap();
        assert!(legacy_retry.prompt.is_some() && legacy_retry.revision.is_none());

        let offered = send(&revise, FeedbackRequest::Submit).unwrap();
        assert_ne!(offered.receipt, legacy.receipt);
        assert_eq!(offered.revision.as_ref(), Some(&publication));
        assert_eq!(
            offered.prompt.unwrap(),
            (
                creator.clone(),
                format!(
                    "Review comments for report, edition {edition}.\nRevision requested for this edition.\n{comments}"
                )
            )
        );
        assert!(store.finish_feedback(&offered.receipt, 0, "held").unwrap());
        assert!(send(&comments, check(&offered.receipt)).is_none());
        assert!(send(&comments, retry(&offered.receipt, 0)).is_none());
        for request in [FeedbackRequest::Submit, check(&offered.receipt)] {
            let saved = send(&revise, request).unwrap();
            assert_eq!(saved.receipt, offered.receipt);
            assert!(saved.prompt.is_none() && saved.revision.is_none());
        }
        let claimed = send(&revise, retry(&offered.receipt, 0)).unwrap();
        assert_eq!(claimed.attempt, 1);
        assert_eq!(claimed.revision.as_ref(), Some(&publication));
        assert!(send(&revise, retry(&offered.receipt, 0)).is_none());
        assert!(store.finish_feedback(&offered.receipt, 1, "held").unwrap());

        store
            .publish(
                &creator,
                "report",
                "Review",
                review_bundle("Different"),
                crate::artifacts::store::PublishIntent::Revise(publication.clone()),
            )
            .unwrap();
        assert!(send(&revise, retry(&offered.receipt, 1)).is_none());
        let old = send(&revise, check(&offered.receipt)).unwrap();
        assert!(old.prompt.is_none() && old.revision.is_none());
    }

    #[test]
    fn verifies_browser_units_and_logical_line_ranges() {
        let nodes = [
            json!({"kind":"line", "text":"hi🌱"}),
            json!({"kind":"line", "text":"there"}),
        ];
        let mut selection = json!({
            "kind":"selection", "node":1, "context":"hi🌱",
            "quote":"🌱", "start":2, "end":4
        });
        assert!(matches_quote(&selection, &nodes));
        selection["end"] = 3.into();
        assert!(!matches_quote(&selection, &nodes));
        let mut lines = json!({
            "kind":"lines", "node":1, "from":1, "through":2, "quote":"hi🌱\nthere"
        });
        assert!(matches_quote(&lines, &nodes));
        lines["through"] = 3.into();
        assert!(!matches_quote(&lines, &nodes));
    }
}
