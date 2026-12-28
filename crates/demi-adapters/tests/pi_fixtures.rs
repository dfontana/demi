//! Replays every S3 recording in `fixtures/pi/` (stdout and stdin records)
//! through the codec and
//! compares the normalized output with `tests/snapshots/pi/<name>.jsonl`.
//! Regenerate with `DEMI_UPDATE_SNAPSHOTS=1 cargo test -p demi-adapters`.

use std::fs;
use std::path::Path;

use demi_adapters::pi::{Decoded, PiCodec};
use demi_protocol::ids::{AgentId, Timestamp};
use serde_json::{Value, json};

fn normalized(d: &Decoded) -> Option<Value> {
    Some(match d {
        // Review witnesses are sideband only; the recorded display and
        // receipt snapshots retain their original projection.
        Decoded::Review(_) => return None,
        Decoded::Event(e) => json!({"event": e}),
        Decoded::Settled(s) => {
            // Workspace feature unification enables serde_json float_roundtrip;
            // summed provider prices can differ in the last binary digit.
            let mut usage = s.usage.clone();
            if let Some(u) = &mut usage {
                u.cost_usd = u.cost_usd.map(|cost| (cost * 1e12).round() / 1e12);
            }
            json!({"settled": {"text": s.text, "status": s.status, "usage": usage}})
        }
        // Response payloads are the driver's business; keep the snapshot to
        // the correlation fields.
        Decoded::Response(r) => {
            json!({"response": {"id": r.id, "command": r.command, "success": r.success}})
        }
        Decoded::TopicReply(witness) => json!({"topicReply": {
            "link": witness.link, "openingId": witness.opening_id, "messageId": witness.message_id
        }}),
        Decoded::Consumed(id) => json!({"consumed": id}),
        Decoded::TurnEnded => json!({"turnEnded": true}),
        Decoded::Cleared(id) => json!({"cleared": id}),
        Decoded::QueueCleared {
            request_id,
            cleared,
            ..
        } => {
            json!({"queueCleared": {"id": request_id, "cleared": cleared}})
        }
        Decoded::QueueClearFailed { request_id, error } => {
            json!({"queueClearFailed": {"id": request_id, "error": error}})
        }
    })
}

#[test]
fn fixtures_match_snapshots() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixtures = root.join("../../fixtures/pi");
    let snapshots = root.join("tests/snapshots/pi");
    let update = std::env::var_os("DEMI_UPDATE_SNAPSHOTS").is_some();
    if update {
        fs::create_dir_all(&snapshots).unwrap();
    }
    let mut names: Vec<_> = fs::read_dir(&fixtures)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    names.sort();
    assert_eq!(names.len(), 5, "expected the five S3 recordings");

    let mut stale = Vec::new();
    for path in names {
        let mut codec = PiCodec::new(AgentId::from("w1"), 1, "s1", "/tmp/demi-spikes/s3/repo");
        let mut out = String::new();
        let mut raw = 0;
        for line in fs::read_to_string(&path).unwrap().lines() {
            let rec: Value = serde_json::from_str(line).unwrap();
            let at = Timestamp((rec["t"].as_f64().unwrap() * 1000.0) as u64);
            let bytes = serde_json::to_vec(&rec["rec"]).unwrap();
            // Both directions, in recorded order, as the shim log holds them.
            let decoded = match rec["dir"].as_str() {
                Some("out") => codec.decode(&bytes, at),
                Some("in") => codec
                    .decode_input(&bytes, at)
                    .into_iter()
                    .map(Decoded::Event)
                    .collect(),
                _ => continue,
            };
            for d in decoded {
                if let Decoded::Response(response) = &d {
                    // Snapshots cover correlation; Pi's exact refusal text is
                    // also part of the record even though not snapshotted.
                    assert_eq!(response.error.as_deref(), rec["rec"]["error"].as_str());
                }
                if matches!(d, Decoded::Event(demi_protocol::event::AgentEvent::Raw(_))) {
                    raw += 1;
                }
                if let Some(normalized) = normalized(&d) {
                    out.push_str(&normalized.to_string());
                    out.push('\n');
                }
            }
        }
        let name = path.file_name().unwrap();
        assert_eq!(raw, 0, "{name:?}: every recorded Pi record is a known type");
        let snap = snapshots.join(name);
        if update {
            fs::write(&snap, &out).unwrap();
        }
        if fs::read_to_string(&snap).unwrap_or_default() != out {
            stale.push(name.to_owned());
        }
    }
    assert!(
        stale.is_empty(),
        "stale snapshots {stale:?}; rerun with DEMI_UPDATE_SNAPSHOTS=1"
    );
}
