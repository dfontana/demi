//! Durable owner-authored feature review state, isolated from demi.db.
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::time::Duration;

use demi_protocol::daemon::RpcError;
use demi_protocol::ids::{FeatureId, ReviewItemId, Timestamp};
use demi_protocol::review::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use crate::{util, workspace::Jj};

const VERSION: i64 = 2;
const DDL: &str = "
CREATE TABLE features(
 feature_id TEXT PRIMARY KEY, title TEXT NOT NULL, repo_identity TEXT NOT NULL,
 workspace_root TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
 hunk_session_id TEXT, managed TEXT);
CREATE TABLE rounds(
 feature_id TEXT NOT NULL REFERENCES features(feature_id), round INTEGER NOT NULL CHECK(round > 0),
 base TEXT NOT NULL, tip TEXT NOT NULL, summary TEXT NOT NULL, files_changed INTEGER NOT NULL CHECK(files_changed >= 0),
 published_at INTEGER NOT NULL, managed_evidence TEXT,
 PRIMARY KEY(feature_id,round));
CREATE TABLE items(
 feature_id TEXT NOT NULL REFERENCES features(feature_id), kind TEXT NOT NULL CHECK(kind IN ('decision','blocker')),
 item_id TEXT NOT NULL, text TEXT NOT NULL, opened_at INTEGER NOT NULL, opened_round INTEGER CHECK(opened_round IS NULL OR opened_round > 0),
 resolution_text TEXT, resolved_at INTEGER, resolved_round INTEGER CHECK(resolved_round IS NULL OR resolved_round > 0),
 CHECK((resolution_text IS NULL AND resolved_at IS NULL AND resolved_round IS NULL) OR (resolution_text IS NOT NULL AND resolved_at IS NOT NULL)),
 PRIMARY KEY(feature_id,kind,item_id),
 FOREIGN KEY(feature_id,opened_round) REFERENCES rounds(feature_id,round),
 FOREIGN KEY(feature_id,resolved_round) REFERENCES rounds(feature_id,round));
CREATE TABLE evidence(
 feature_id TEXT NOT NULL, item_id TEXT NOT NULL, round INTEGER NOT NULL CHECK(round > 0), tip TEXT NOT NULL,
 label TEXT NOT NULL, outcome TEXT NOT NULL CHECK(outcome IN ('pass','fail','gap')), detail TEXT NOT NULL, at INTEGER NOT NULL,
 PRIMARY KEY(feature_id,item_id),
 FOREIGN KEY(feature_id,round) REFERENCES rounds(feature_id,round));
CREATE TABLE approvals(
 feature_id TEXT NOT NULL, item_id TEXT NOT NULL, round INTEGER NOT NULL CHECK(round > 0), tip TEXT NOT NULL,
 outcome TEXT NOT NULL CHECK(outcome IN ('approve','withdraw')), text TEXT NOT NULL, at INTEGER NOT NULL,
 PRIMARY KEY(feature_id,item_id),
 FOREIGN KEY(feature_id,round) REFERENCES rounds(feature_id,round));
";

type ReviewResult<T> = Result<T, RpcError>;

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::INVALID_PARAMS, message)
}

fn refused(message: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::REFUSED, message)
}

fn storage(context: &str, error: impl Display) -> RpcError {
    refused(format!("review storage {context}: {error}"))
}

fn valid_ulid(value: &str) -> bool {
    value.len() == 26
        && value.as_bytes()[0] <= b'7'
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'H' | b'J'..=b'K' | b'M'..=b'N' | b'P'..=b'T' | b'V'..=b'Z'))
}

fn validate_feature_id(id: &FeatureId) -> ReviewResult<()> {
    if valid_ulid(&id.0) {
        Ok(())
    } else {
        Err(invalid("featureId must be a full ULID"))
    }
}

fn valid_workspace_id(value: &str) -> bool {
    value.len() == 26
        && value.as_bytes()[0] <= b'7'
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'h' | b'j'..=b'k' | b'm'..=b'n' | b'p'..=b't' | b'v'..=b'z'))
}

fn validate_item_id(id: &ReviewItemId) -> ReviewResult<()> {
    if valid_ulid(&id.0) {
        Ok(())
    } else {
        Err(invalid("itemId must be a full ULID"))
    }
}

fn valid_text(value: &str, max_bytes: usize, multiline: bool) -> bool {
    !value.trim().is_empty()
        && value.len() <= max_bytes
        && !value
            .chars()
            .any(|c| c.is_control() && !(multiline && matches!(c, '\n' | '\t')))
}

fn validate_text(field: &str, value: &str, max_bytes: usize, multiline: bool) -> ReviewResult<()> {
    if valid_text(value, max_bytes, multiline) {
        Ok(())
    } else {
        Err(invalid(format!(
            "{field} must be nonblank, at most {max_bytes} UTF-8 bytes, and contain no disallowed control characters"
        )))
    }
}

fn valid_commit_id(id: &str) -> bool {
    id.len() == 40
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_non_root_commit_id(id: &str) -> bool {
    valid_commit_id(id) && id != "0000000000000000000000000000000000000000"
}

fn validate_round_number(round: RoundNo, field: &str) -> ReviewResult<()> {
    if round > 0 {
        Ok(())
    } else {
        Err(invalid(format!("{field} must be greater than zero")))
    }
}

fn validate_repo_dir(repo_dir: &str) -> ReviewResult<()> {
    let path = Path::new(repo_dir);
    if !path.is_absolute() || repo_dir.chars().any(char::is_control) {
        return Err(invalid(
            "repoDir must be an absolute UTF-8 path without control characters",
        ));
    }
    Ok(())
}

fn validate_session_id(session_id: Option<&str>) -> ReviewResult<()> {
    let Some(session_id) = session_id else {
        return Ok(());
    };
    if session_id.is_empty()
        || session_id.len() > 256
        || session_id.starts_with('-')
        || session_id
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid(
            "sessionId must be 1–256 UTF-8 bytes, without whitespace or control characters, and must not start with '-'",
        ));
    }
    Ok(())
}

fn validate_pair_inputs(base: &str, tip: &str) -> ReviewResult<()> {
    if !valid_commit_id(base) || !valid_commit_id(tip) {
        return Err(invalid(
            "base and tip must be lowercase full 40-hex commit IDs",
        ));
    }
    if base == tip || !valid_non_root_commit_id(base) || !valid_non_root_commit_id(tip) {
        return Err(invalid("base and tip must be distinct non-root commit IDs"));
    }
    Ok(())
}

fn open_db(path: &Path) -> ReviewResult<Connection> {
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )
    .map_err(|e| storage(&format!("open {}", path.display()), e))?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| storage("configure busy timeout", e))?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(|e| storage("enable foreign keys", e))?;
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| storage("read schema version", e))?;
    if version != 0 && version != 1 && version != VERSION {
        return Err(refused(format!(
            "unsupported review database schema version {version}"
        )));
    }
    if version == 1 {
        // Additive handoff metadata preserves every existing standalone review.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| storage("begin managed-review migration", e))?;
        let version: i64 = tx
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| storage("recheck schema version", e))?;
        if version == 1 {
            tx.execute_batch(
                "ALTER TABLE features ADD COLUMN managed TEXT;
                 ALTER TABLE rounds ADD COLUMN managed_evidence TEXT;",
            )
            .map_err(|e| storage("migrate managed-review metadata", e))?;
            tx.pragma_update(None, "user_version", VERSION)
                .map_err(|e| storage("set migrated schema version", e))?;
        } else if version != VERSION {
            return Err(refused(format!(
                "unsupported review database schema version {version}"
            )));
        }
        tx.commit()
            .map_err(|e| storage("commit managed-review migration", e))?;
    }
    if version == 0 {
        // Serialize the first open, and keep the existing journal mode. A
        // concurrent caller may initialize the DB before this lock is acquired.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| storage("begin schema transaction", e))?;
        let version: i64 = tx
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(|e| storage("recheck schema version", e))?;
        if version == 0 {
            let objects: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table','index','view','trigger') AND name NOT LIKE 'sqlite_%'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| storage("inspect unversioned database", e))?;
            if objects != 0 {
                return Err(refused(
                    "unversioned review database already contains schema objects; refusing to initialize it",
                ));
            }
            tx.execute_batch(DDL)
                .map_err(|e| storage("initialize schema", e))?;
            tx.pragma_update(None, "user_version", VERSION)
                .map_err(|e| storage("set schema version", e))?;
        } else if version != VERSION {
            return Err(refused(format!(
                "unsupported review database schema version {version}"
            )));
        }
        tx.commit()
            .map_err(|e| storage("commit schema transaction", e))?;
    }
    Ok(conn)
}

fn sql_time(value: Timestamp) -> ReviewResult<i64> {
    i64::try_from(value.0).map_err(|_| refused("review timestamp is outside SQLite's range"))
}

fn timestamp(value: i64, field: &str) -> ReviewResult<Timestamp> {
    u64::try_from(value)
        .map(Timestamp)
        .map_err(|_| storage(field, "stored timestamp is negative"))
}

fn round_no(value: i64, field: &str) -> ReviewResult<RoundNo> {
    u32::try_from(value)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| storage(field, "stored round is outside the valid range"))
}

fn count_u32(value: i64, field: &str) -> ReviewResult<u32> {
    u32::try_from(value).map_err(|_| storage(field, "stored count is outside the valid range"))
}

fn stored_text(value: &str, field: &str, max: usize, multiline: bool) -> ReviewResult<()> {
    if valid_text(value, max, multiline) {
        Ok(())
    } else {
        Err(storage(field, "stored text violates review validation"))
    }
}

fn stored_ulid(value: String, field: &str) -> ReviewResult<String> {
    if valid_ulid(&value) {
        Ok(value)
    } else {
        Err(storage(field, "stored identifier is not a ULID"))
    }
}

fn stored_commit(value: String, field: &str) -> ReviewResult<String> {
    if valid_commit_id(&value) && value != "0000000000000000000000000000000000000000" {
        Ok(value)
    } else {
        Err(storage(field, "stored commit ID is invalid"))
    }
}

fn validate_management_values(managed: &ReviewManagement) -> ReviewResult<()> {
    let _ = stored_ulid(managed.lead_id.0.clone(), "decode managed lead ID")?;
    if !valid_workspace_id(&managed.workspace_id.0) {
        return Err(storage(
            "decode managed workspace ID",
            "identifier is not a lowercase ULID",
        ));
    }
    stored_text(&managed.lead_name, "decode managed lead name", 120, false)?;
    stored_text(
        &managed.workspace_name,
        "decode managed workspace name",
        120,
        false,
    )?;
    if !Path::new(&managed.workspace_root).is_absolute()
        || managed.workspace_root.chars().any(char::is_control)
    {
        return Err(storage(
            "decode managed workspace path",
            "path is not absolute and clean",
        ));
    }
    if !valid_non_root_commit_id(&managed.pinned_base) {
        return Err(storage("decode managed base", "commit ID is invalid"));
    }
    Ok(())
}

fn decode_management(raw: Option<String>) -> ReviewResult<Option<ReviewManagement>> {
    raw.map(|raw| {
        let managed: ReviewManagement =
            serde_json::from_str(&raw).map_err(|e| storage("decode managed feature", e))?;
        validate_management_values(&managed)?;
        Ok(managed)
    })
    .transpose()
}

fn decode_managed_evidence(
    raw: Option<String>,
    _base: &str,
    tip: &str,
) -> ReviewResult<Option<ManagedPublishEvidence>> {
    let evidence = raw
        .map(|raw| {
            serde_json::from_str::<ManagedPublishEvidence>(&raw)
                .map_err(|e| storage("decode managed publish evidence", e))
        })
        .transpose()?;
    if let Some(evidence) = &evidence {
        if evidence.descendant_agents != 0 || evidence.descendant_workspaces != 0 {
            return Err(storage(
                "decode managed publish evidence",
                "evidence does not describe a clean handoff",
            ));
        }
        let _ = stored_commit(tip.to_owned(), "decode managed round tip")?;
        i64::try_from(evidence.verified_at.0).map_err(|_| {
            storage(
                "decode managed verification timestamp",
                "timestamp is outside SQLite's range",
            )
        })?;
    }
    Ok(evidence)
}

fn outcome(value: &str) -> ReviewResult<EvidenceOutcome> {
    match value {
        "pass" => Ok(EvidenceOutcome::Pass),
        "fail" => Ok(EvidenceOutcome::Fail),
        "gap" => Ok(EvidenceOutcome::Gap),
        _ => Err(storage("decode evidence", "unknown outcome")),
    }
}

fn approval_outcome(value: &str) -> ReviewResult<ApprovalOutcome> {
    match value {
        "approve" => Ok(ApprovalOutcome::Approve),
        "withdraw" => Ok(ApprovalOutcome::Withdraw),
        _ => Err(storage("decode approval", "unknown outcome")),
    }
}

#[derive(Debug)]
struct StoredFeature {
    feature_id: FeatureId,
    title: String,
    repo_identity: String,
    workspace_root: String,
    updated_at: Timestamp,
    hunk_session_id: Option<String>,
    managed: Option<ReviewManagement>,
}

fn load_feature(conn: &Connection, id: &FeatureId) -> ReviewResult<StoredFeature> {
    let raw = conn
        .query_row(
            "SELECT feature_id,title,repo_identity,workspace_root,updated_at,hunk_session_id,managed FROM features WHERE feature_id=?1",
            params![id.0],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            },
        )
        .optional()
        .map_err(|e| storage("read feature", e))?;
    let Some((
        feature_id,
        title,
        repo_identity,
        workspace_root,
        updated_at,
        hunk_session_id,
        managed,
    )) = raw
    else {
        return Err(refused(format!("unknown feature {id}")));
    };
    let feature_id = stored_ulid(feature_id, "decode feature ID")?;
    stored_text(&title, "decode feature title", 120, false)?;
    for (path, name) in [
        (&repo_identity, "repository identity"),
        (&workspace_root, "workspace root"),
    ] {
        if !Path::new(path).is_absolute() || path.chars().any(char::is_control) {
            return Err(storage(name, "stored path is not an absolute clean path"));
        }
    }
    if let Some(session_id) = &hunk_session_id
        && (session_id.is_empty()
            || session_id.len() > 256
            || session_id.starts_with('-')
            || session_id
                .chars()
                .any(|c| c.is_whitespace() || c.is_control()))
    {
        return Err(storage(
            "decode Hunk session ID",
            "stored session ID is invalid",
        ));
    }
    Ok(StoredFeature {
        feature_id: FeatureId(feature_id),
        title,
        repo_identity,
        workspace_root,
        updated_at: timestamp(updated_at, "decode feature timestamp")?,
        hunk_session_id,
        managed: decode_management(managed)?,
    })
}

type RawRoundRow = (i64, String, String, String, i64, i64, Option<String>);

fn read_round_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawRoundRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn load_rounds(conn: &Connection, feature_id: &FeatureId) -> ReviewResult<Vec<ReviewRound>> {
    let raw = conn
        .prepare(
            "SELECT round,base,tip,summary,published_at,files_changed,managed_evidence FROM rounds WHERE feature_id=?1 ORDER BY round DESC",
        )
        .and_then(|mut stmt| {
            stmt.query_map(params![feature_id.0], read_round_row)?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|e| storage("read rounds", e))?;
    raw.into_iter()
        .map(
            |(round, base, tip, summary, published_at, files_changed, managed_evidence)| {
                let round = round_no(round, "decode round number")?;
                let base = stored_commit(base, "decode round base")?;
                let tip = stored_commit(tip, "decode round tip")?;
                if base == tip {
                    return Err(storage("decode round", "base and tip are identical"));
                }
                stored_text(&summary, "decode round summary", 512, true)?;
                let managed_evidence = decode_managed_evidence(managed_evidence, &base, &tip)?;
                Ok(ReviewRound {
                    round,
                    base,
                    tip,
                    summary,
                    published_at: timestamp(published_at, "decode round timestamp")?,
                    files_changed: count_u32(files_changed, "decode changed-file count")?,
                    managed_evidence,
                })
            },
        )
        .collect()
}

fn read_evidence(
    conn: &Connection,
    feature_id: &FeatureId,
    selected: &ReviewRound,
) -> ReviewResult<Vec<Evidence>> {
    let raw = conn
        .prepare(
            "SELECT item_id,round,tip,label,outcome,detail,at FROM evidence WHERE feature_id=?1 AND round=?2 ORDER BY at DESC,item_id ASC",
        )
        .and_then(|mut stmt| {
            stmt.query_map(params![feature_id.0, i64::from(selected.round)], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|e| storage("read evidence", e))?;
    raw.into_iter()
        .map(|(item_id, round, tip, label, outcome_value, detail, at)| {
            let item_id = stored_ulid(item_id, "decode evidence ID")?;
            let round = round_no(round, "decode evidence round")?;
            let tip = stored_commit(tip, "decode evidence tip")?;
            if round != selected.round || tip != selected.tip {
                return Err(storage(
                    "decode evidence",
                    "evidence does not match its pinned round tip",
                ));
            }
            stored_text(&label, "decode evidence label", 120, false)?;
            stored_text(&detail, "decode evidence detail", 4096, true)?;
            Ok(Evidence {
                item_id: ReviewItemId(item_id),
                round,
                tip,
                label,
                outcome: outcome(&outcome_value)?,
                detail,
                at: timestamp(at, "decode evidence timestamp")?,
            })
        })
        .collect()
}

fn read_approval(
    conn: &Connection,
    feature_id: &FeatureId,
    selected: &ReviewRound,
) -> ReviewResult<Option<Approval>> {
    let raw = conn
        .query_row(
            "SELECT item_id,round,tip,outcome,text,at FROM approvals WHERE feature_id=?1 AND round=?2 ORDER BY rowid DESC LIMIT 1",
            params![feature_id.0, i64::from(selected.round)],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()
        .map_err(|e| storage("read approval", e))?;
    let Some((item_id, round, tip, outcome_value, text, at)) = raw else {
        return Ok(None);
    };
    let _ = stored_ulid(item_id, "decode approval ID")?;
    let round = round_no(round, "decode approval round")?;
    let tip = stored_commit(tip, "decode approval tip")?;
    if round != selected.round || tip != selected.tip {
        return Err(storage(
            "decode approval",
            "approval does not match its pinned round tip",
        ));
    }
    stored_text(&text, "decode approval text", 4096, true)?;
    Ok(Some(Approval {
        round,
        tip,
        outcome: approval_outcome(&outcome_value)?,
        text,
        at: timestamp(at, "decode approval timestamp")?,
    }))
}

fn load_summary(conn: &Connection, id: &FeatureId) -> ReviewResult<ReviewSummary> {
    let feature = load_feature(conn, id)?;
    let rounds = load_rounds(conn, id)?;
    match &feature.managed {
        Some(_) if rounds.is_empty() => {
            return Err(storage(
                "decode managed feature",
                "managed feature has no handoff round",
            ));
        }
        Some(managed) => {
            for round in &rounds {
                if round.managed_evidence.is_none() {
                    return Err(storage(
                        "decode managed feature",
                        "managed round lacks provenance evidence",
                    ));
                }
                if round.base != managed.pinned_base {
                    return Err(storage(
                        "decode managed feature",
                        "round provenance does not match the bound lead workspace",
                    ));
                }
            }
        }
        None if rounds.iter().any(|round| round.managed_evidence.is_some()) => {
            return Err(storage(
                "decode review rounds",
                "managed round evidence has no feature binding",
            ));
        }
        None => {}
    }
    let current_round = rounds.first().cloned();
    let (current_evidence, current_approval) = if let Some(round) = &current_round {
        let evidence = read_evidence(conn, id, round)?;
        let mut counts = EvidenceCounts::default();
        for entry in evidence {
            match entry.outcome {
                EvidenceOutcome::Pass => {
                    counts.pass = counts
                        .pass
                        .checked_add(1)
                        .ok_or_else(|| storage("count evidence", "count overflow"))?
                }
                EvidenceOutcome::Fail => {
                    counts.fail = counts
                        .fail
                        .checked_add(1)
                        .ok_or_else(|| storage("count evidence", "count overflow"))?
                }
                EvidenceOutcome::Gap => {
                    counts.gap = counts
                        .gap
                        .checked_add(1)
                        .ok_or_else(|| storage("count evidence", "count overflow"))?
                }
            }
        }
        (counts, read_approval(conn, id, round)?)
    } else {
        (EvidenceCounts::default(), None)
    };
    let pending_decisions = count_open_items(conn, id, "decision")?;
    let open_blockers = count_open_items(conn, id, "blocker")?;
    Ok(ReviewSummary {
        feature_id: feature.feature_id,
        title: feature.title,
        workspace_root: feature.workspace_root,
        updated_at: feature.updated_at,
        current_round,
        pending_decisions,
        open_blockers,
        current_evidence,
        current_approval,
        hunk_session_id: feature.hunk_session_id,
        managed: feature.managed,
    })
}

fn count_open_items(conn: &Connection, feature_id: &FeatureId, kind: &str) -> ReviewResult<u32> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM items WHERE feature_id=?1 AND kind=?2 AND resolution_text IS NULL",
            params![feature_id.0, kind],
            |row| row.get(0),
        )
        .map_err(|e| storage("count open items", e))?;
    count_u32(count, "decode open-item count")
}

fn load_items(
    conn: &Connection,
    feature_id: &FeatureId,
    kind: &str,
) -> ReviewResult<Vec<ReviewItem>> {
    let raw = conn
        .prepare(
            "SELECT item_id,text,opened_at,opened_round,resolution_text,resolved_at,resolved_round FROM items WHERE feature_id=?1 AND kind=?2 ORDER BY CASE WHEN resolution_text IS NULL THEN 0 ELSE 1 END,opened_at DESC,item_id ASC",
        )
        .and_then(|mut stmt| {
            stmt.query_map(params![feature_id.0, kind], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|e| storage("read review items", e))?;
    raw.into_iter()
        .map(
            |(
                item_id,
                text,
                opened_at,
                opened_round,
                resolution_text,
                resolved_at,
                resolved_round,
            )| {
                let item_id = stored_ulid(item_id, "decode review item ID")?;
                stored_text(&text, "decode review item text", 4096, true)?;
                let opened_round = opened_round
                    .map(|n| round_no(n, "decode item open round"))
                    .transpose()?;
                let resolution = match (resolution_text, resolved_at) {
                    (None, None) if resolved_round.is_none() => None,
                    (Some(text), Some(at)) => {
                        stored_text(&text, "decode item resolution", 4096, true)?;
                        Some(Resolution {
                            text,
                            at: timestamp(at, "decode item resolution timestamp")?,
                            round: resolved_round
                                .map(|n| round_no(n, "decode item resolution round"))
                                .transpose()?,
                        })
                    }
                    _ => {
                        return Err(storage(
                            "decode review item",
                            "incomplete resolution fields",
                        ));
                    }
                };
                Ok(ReviewItem {
                    item_id: ReviewItemId(item_id),
                    text,
                    opened_at: timestamp(opened_at, "decode item open timestamp")?,
                    opened_round,
                    resolution,
                })
            },
        )
        .collect()
}

fn load_detail(
    conn: &Connection,
    id: &FeatureId,
    requested_round: Option<RoundNo>,
) -> ReviewResult<ReviewDetail> {
    let feature = load_summary(conn, id)?;
    let rounds = load_rounds(conn, id)?;
    let selected_round = match requested_round {
        Some(round) => rounds
            .iter()
            .find(|entry| entry.round == round)
            .cloned()
            .ok_or_else(|| refused(format!("feature {id} has no review round {round}")))?,
        None => match rounds.first() {
            Some(round) => round.clone(),
            None => {
                return Ok(ReviewDetail {
                    feature,
                    rounds,
                    selected_round: None,
                    decisions: load_items(conn, id, "decision")?,
                    blockers: load_items(conn, id, "blocker")?,
                    evidence: Vec::new(),
                    approval: None,
                });
            }
        },
    };
    let evidence = read_evidence(conn, id, &selected_round)?;
    let approval = read_approval(conn, id, &selected_round)?;
    Ok(ReviewDetail {
        feature,
        rounds,
        selected_round: Some(selected_round),
        decisions: load_items(conn, id, "decision")?,
        blockers: load_items(conn, id, "blocker")?,
        evidence,
        approval,
    })
}

fn update_timestamp(conn: &Connection, id: &FeatureId, at: Timestamp) -> ReviewResult<()> {
    let changed = conn
        .execute(
            "UPDATE features SET updated_at=?1 WHERE feature_id=?2",
            params![sql_time(at)?, id.0],
        )
        .map_err(|e| storage("update feature timestamp", e))?;
    if changed == 1 {
        Ok(())
    } else {
        Err(refused(format!("unknown feature {id}")))
    }
}

fn read_latest_rounds(conn: &Connection, id: &FeatureId) -> ReviewResult<Vec<ReviewRound>> {
    load_rounds(conn, id)
}

fn fresh_item_id() -> ReviewItemId {
    ReviewItemId(util::ulid())
}

/// Lists feature summaries in most-recently-updated order (stable by ID).
pub(crate) fn list(db: &Path) -> Result<Vec<ReviewSummary>, RpcError> {
    let mut conn = open_db(db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(|e| storage("begin list snapshot", e))?;
    let ids = tx
        .prepare("SELECT feature_id FROM features ORDER BY updated_at DESC,feature_id ASC")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|e| storage("list feature IDs", e))?;
    let mut summaries = Vec::with_capacity(ids.len());
    for id in ids {
        let id = FeatureId(stored_ulid(id, "decode listed feature ID")?);
        summaries.push(load_summary(&tx, &id)?);
    }
    tx.commit()
        .map_err(|e| storage("finish list snapshot", e))?;
    Ok(summaries)
}

/// Loads one feature and optionally selects an archived round.
pub(crate) fn get(db: &Path, p: ReviewGetParams) -> Result<ReviewDetail, RpcError> {
    validate_feature_id(&p.feature_id)?;
    if let Some(round) = p.round {
        validate_round_number(round, "round")?;
    }
    let mut conn = open_db(db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Deferred)
        .map_err(|e| storage("begin get snapshot", e))?;
    let detail = load_detail(&tx, &p.feature_id, p.round)?;
    tx.commit().map_err(|e| storage("finish get snapshot", e))?;
    Ok(detail)
}

/// Creates a durable feature attached to a canonical Git-backed jj workspace.
pub(crate) fn create(db: &Path, jj: &Jj, p: ReviewCreateParams) -> Result<ReviewSummary, RpcError> {
    validate_repo_dir(&p.repo_dir)?;
    let title = p.title.trim();
    validate_text("title", title, 120, false)?;
    let (workspace_root, repo_identity) = jj
        .review_workspace(Path::new(&p.repo_dir))
        .map_err(|e| refused(format!("cannot identify review repository: {e}")))?;
    let workspace_root = workspace_root
        .to_str()
        .ok_or_else(|| refused("review workspace root is not valid UTF-8"))?;
    let repo_identity = repo_identity
        .to_str()
        .ok_or_else(|| refused("review repository identity is not valid UTF-8"))?;
    let id = FeatureId(util::ulid());
    let at = util::now();
    let at_sql = sql_time(at)?;
    let mut conn = open_db(db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| storage("begin create transaction", e))?;
    tx.execute(
        "INSERT INTO features(feature_id,title,repo_identity,workspace_root,created_at,updated_at,hunk_session_id) VALUES(?1,?2,?3,?4,?5,?5,NULL)",
        params![id.0, title, repo_identity, workspace_root, at_sql],
    )
    .map_err(|e| storage("create feature", e))?;
    let summary = load_summary(&tx, &id)?;
    tx.commit()
        .map_err(|e| storage("commit feature creation", e))?;
    Ok(summary)
}

/// Validates a read-only jj pair, then publishes it with an atomic expected-round check.
#[cfg(test)]
pub(crate) fn publish(db: &Path, jj: &Jj, p: ReviewPublishParams) -> Result<ReviewRound, RpcError> {
    publish_checked(db, jj, p, &[])
}

pub(crate) fn publish_checked(
    db: &Path,
    jj: &Jj,
    p: ReviewPublishParams,
    managed_workspace_roots: &[PathBuf],
) -> Result<ReviewRound, RpcError> {
    validate_feature_id(&p.feature_id)?;
    if let Some(round) = p.expected_round {
        validate_round_number(round, "expectedRound")?;
    }
    validate_pair_inputs(&p.base, &p.tip)?;
    validate_text("summary", &p.summary, 512, true)?;

    // Fetch the pinned workspace without holding a transaction while jj runs.
    let mut conn = open_db(db)?;
    let feature = load_feature(&conn, &p.feature_id)?;
    if feature.managed.is_some() {
        return Err(refused(
            "this feature is bound to a managed project lead; only its scoped handoff can publish rounds",
        ));
    }
    let saved_root = PathBuf::from(&feature.workspace_root);
    if managed_workspace_roots
        .iter()
        .any(|root| root == &saved_root)
    {
        return Err(refused(
            "this feature is rooted in a registered managed workspace; publish it through the scoped project-lead handoff",
        ));
    }
    let (workspace_root, repo_identity) = jj
        .review_workspace(&saved_root)
        .map_err(|e| refused(format!("cannot revalidate review repository: {e}")))?;
    if workspace_root != saved_root
        || workspace_root.to_str() != Some(feature.workspace_root.as_str())
        || repo_identity.to_str() != Some(feature.repo_identity.as_str())
    {
        return Err(refused(
            "review workspace or owning repository changed; create a new feature for the current checkout",
        ));
    }
    let files_changed = jj
        .review_pair(&workspace_root, &p.base, &p.tip)
        .map_err(|e| refused(format!("cannot validate review commit pair: {e}")))?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| storage("begin publish transaction", e))?;
    let latest = read_latest_rounds(&tx, &p.feature_id)?;
    let current = latest.first();
    let current_no = current.map(|round| round.round);
    if current_no != p.expected_round {
        return Err(refused(format!(
            "stale review round: expected {:?}, current {:?}; reread feature {} before retrying",
            p.expected_round, current_no, p.feature_id
        )));
    }
    if current.is_some_and(|round| round.base == p.base && round.tip == p.tip) {
        return Err(refused(
            "this exact base/tip pair is already the latest round; record additional evidence instead",
        ));
    }
    let next_round = match current_no {
        Some(n) => n
            .checked_add(1)
            .ok_or_else(|| refused("review round number is exhausted"))?,
        None => 1,
    };
    let at = util::now();
    let at_sql = sql_time(at)?;
    tx.execute(
        "INSERT INTO rounds(feature_id,round,base,tip,summary,files_changed,published_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![p.feature_id.0, i64::from(next_round), p.base, p.tip, p.summary, i64::from(files_changed), at_sql],
    )
    .map_err(|e| storage("publish review round", e))?;
    update_timestamp(&tx, &p.feature_id, at)?;
    let round = load_rounds(&tx, &p.feature_id)?
        .into_iter()
        .find(|round| round.round == next_round)
        .ok_or_else(|| storage("read published round", "inserted round is missing"))?;
    tx.commit().map_err(|e| storage("commit review round", e))?;
    Ok(round)
}

/// Publishes one registry-verified project-lead handoff. The caller identity
/// and `ReviewManagement` are derived by the server, never from tool params.
pub(crate) fn lead_publish(
    db: &Path,
    jj: &Jj,
    p: ReviewLeadPublishParams,
    managed: ReviewManagement,
    verified_at: Timestamp,
) -> Result<ReviewLeadPublishResult, RpcError> {
    validate_management_values(&managed)?;
    validate_pair_inputs(&p.base, &p.tip)?;
    validate_text("summary", &p.summary, 512, true)?;
    if p.base != managed.pinned_base {
        return Err(refused(format!(
            "managed handoff base must match the lead workspace's pinned base {}",
            managed.pinned_base
        )));
    }
    if let Some(round) = p.expected_round {
        validate_round_number(round, "expectedRound")?;
    }
    let (creating, title) = match (p.feature_id.as_ref(), p.title.as_deref()) {
        (None, Some(title)) if p.expected_round.is_none() => {
            validate_text("title", title.trim(), 120, false)?;
            (true, title.trim().to_owned())
        }
        (None, Some(_)) => {
            return Err(invalid(
                "the first managed handoff must use a null expectedRound",
            ));
        }
        (None, None) => return Err(invalid("title is required for the first managed handoff")),
        (Some(_), Some(_)) => return Err(invalid("title and featureId are mutually exclusive")),
        (Some(_), None) => (false, String::new()),
    };
    if let Some(feature_id) = &p.feature_id {
        validate_feature_id(feature_id)?;
    }

    let mut conn = open_db(db)?;
    // Refuse a wrong, external, or other lead's feature before any managed
    // workspace snapshot. IDs cannot claim an existing manual review.
    let existing_feature = p
        .feature_id
        .as_ref()
        .map(|id| load_feature(&conn, id))
        .transpose()?;
    if existing_feature.as_ref().is_some_and(|feature| {
        feature.managed.as_ref() != Some(&managed)
            || feature.workspace_root != managed.workspace_root
    }) {
        return Err(refused(
            "feature is not already bound to this exact project lead and workspace",
        ));
    }

    let saved_root = PathBuf::from(&managed.workspace_root);
    let (workspace_root, repo_identity) = jj
        .review_workspace(&saved_root)
        .map_err(|e| refused(format!("cannot revalidate managed lead workspace: {e}")))?;
    if workspace_root != saved_root
        || workspace_root.to_str() != Some(managed.workspace_root.as_str())
    {
        return Err(refused(
            "managed lead workspace path changed; refuse to publish from a replacement workspace",
        ));
    }
    let repo_identity = repo_identity
        .to_str()
        .ok_or_else(|| refused("managed lead repository identity is not valid UTF-8"))?;
    if existing_feature
        .as_ref()
        .is_some_and(|feature| feature.repo_identity != repo_identity)
    {
        return Err(refused(
            "feature repository no longer matches the managed lead workspace store",
        ));
    }

    // The bridge handoff intentionally checkpoints only the already-verified
    // managed lead workspace. Standalone owner review remains read-only.
    jj.snapshot(&workspace_root)
        .map_err(|e| refused(format!("cannot snapshot managed lead workspace: {e}")))?;
    let current_tip = jj
        .resolve(&workspace_root, "@")
        .map_err(|e| refused(format!("cannot resolve current lead workspace tip: {e}")))?;
    if current_tip != p.tip {
        return Err(refused(format!(
            "managed workspace was snapshotted at {current_tip}; retry the handoff with that exact tip ID",
        )));
    }
    let files_changed = jj
        .review_pair(&workspace_root, &p.base, &p.tip)
        .map_err(|e| refused(format!("cannot validate managed review pair: {e}")))?;
    jj.review_lineage(&workspace_root, &p.base, &p.tip)
        .map_err(|e| {
            refused(format!(
                "managed handoff is not a linear conflict-free lineage: {e}"
            ))
        })?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| storage("begin managed publish transaction", e))?;
    let feature_id = if creating {
        let feature_id = FeatureId(util::ulid());
        let at_sql = sql_time(util::now())?;
        tx.execute(
            "INSERT INTO features(feature_id,title,repo_identity,workspace_root,created_at,updated_at,hunk_session_id,managed) VALUES(?1,?2,?3,?4,?5,?5,NULL,?6)",
            params![
                feature_id.0,
                title,
                repo_identity,
                managed.workspace_root,
                at_sql,
                serde_json::to_string(&managed).map_err(|e| storage("encode managed review", e))?,
            ],
        )
        .map_err(|e| storage("create managed feature", e))?;
        feature_id
    } else {
        p.feature_id
            .clone()
            .expect("non-creating request has a feature ID")
    };

    let latest = read_latest_rounds(&tx, &feature_id)?;
    let current = latest.first();
    let current_no = current.map(|round| round.round);
    if creating {
        if current_no.is_some() {
            return Err(storage(
                "create managed feature",
                "new feature already has rounds",
            ));
        }
    } else if current_no != p.expected_round {
        return Err(refused(format!(
            "stale managed review round: expected {:?}, current {:?}; reread feature {} before retrying",
            p.expected_round, current_no, feature_id
        )));
    }
    if current.is_some_and(|round| round.base == p.base && round.tip == p.tip) {
        return Err(refused(
            "this exact base/tip pair is already the latest managed round; record additional evidence instead",
        ));
    }
    let next_round = match current_no {
        Some(n) => n
            .checked_add(1)
            .ok_or_else(|| refused("review round number is exhausted"))?,
        None => 1,
    };
    let at = util::now();
    let managed_evidence = ManagedPublishEvidence {
        descendant_agents: 0,
        descendant_workspaces: 0,
        verified_at,
    };
    tx.execute(
        "INSERT INTO rounds(feature_id,round,base,tip,summary,files_changed,published_at,managed_evidence) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            feature_id.0,
            i64::from(next_round),
            p.base,
            p.tip,
            p.summary,
            i64::from(files_changed),
            sql_time(at)?,
            serde_json::to_string(&managed_evidence).map_err(|e| storage("encode handoff evidence", e))?,
        ],
    )
    .map_err(|e| storage("publish managed review round", e))?;
    update_timestamp(&tx, &feature_id, at)?;
    let detail = load_detail(&tx, &feature_id, None)?;
    let result = ReviewLeadPublishResult {
        feature_id,
        managed: detail
            .feature
            .managed
            .ok_or_else(|| storage("read managed review", "feature binding is missing"))?,
        round: detail
            .selected_round
            .ok_or_else(|| storage("read managed review", "published round is missing"))?,
    };
    tx.commit()
        .map_err(|e| storage("commit managed review round", e))?;
    Ok(result)
}

fn validate_record(entry: &ReviewRecord) -> ReviewResult<()> {
    match entry {
        ReviewRecord::DecisionOpen { text } | ReviewRecord::BlockerOpen { text } => {
            validate_text("text", text, 4096, true)
        }
        ReviewRecord::DecisionResolve { item_id, text }
        | ReviewRecord::BlockerResolve { item_id, text } => {
            validate_item_id(item_id)?;
            validate_text("resolution", text, 4096, true)
        }
        ReviewRecord::Evidence {
            round,
            tip,
            label,
            detail,
            ..
        } => {
            validate_round_number(*round, "round")?;
            if !valid_non_root_commit_id(tip) {
                return Err(invalid(
                    "tip must be a non-root lowercase full 40-hex commit ID",
                ));
            }
            validate_text("label", label, 120, false)?;
            validate_text("detail", detail, 4096, true)
        }
        ReviewRecord::Approval {
            round, tip, text, ..
        } => {
            validate_round_number(*round, "round")?;
            if !valid_non_root_commit_id(tip) {
                return Err(invalid(
                    "tip must be a non-root lowercase full 40-hex commit ID",
                ));
            }
            validate_text("approval text", text, 4096, true)
        }
    }
}

fn latest_for_round(
    conn: &Connection,
    id: &FeatureId,
    round_no: RoundNo,
) -> ReviewResult<ReviewRound> {
    load_rounds(conn, id)?
        .into_iter()
        .find(|round| round.round == round_no)
        .ok_or_else(|| refused(format!("feature {id} has no review round {round_no}")))
}

fn resolve_item(
    conn: &Connection,
    id: &FeatureId,
    kind: &str,
    item_id: &ReviewItemId,
    text: &str,
    at: Timestamp,
) -> ReviewResult<()> {
    let state = conn
        .query_row(
            "SELECT resolution_text,resolved_at,resolved_round FROM items WHERE feature_id=?1 AND kind=?2 AND item_id=?3",
            params![id.0, kind, item_id.0],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()
        .map_err(|e| storage("check item resolution", e))?;
    let Some((resolution, resolved_at, resolved_round)) = state else {
        return Err(refused(format!("unknown {kind} item {item_id}")));
    };
    match (resolution, resolved_at, resolved_round) {
        (None, None, None) => {}
        (Some(_), Some(_), _) => {
            return Err(refused(format!(
                "{kind} item {item_id} is already resolved"
            )));
        }
        _ => {
            return Err(storage(
                "check item resolution",
                "incomplete resolution fields",
            ));
        }
    }
    let current_round = load_rounds(conn, id)?.first().map(|round| round.round);
    let changed = conn
        .execute(
            "UPDATE items SET resolution_text=?1,resolved_at=?2,resolved_round=?3 WHERE feature_id=?4 AND kind=?5 AND item_id=?6 AND resolution_text IS NULL AND resolved_at IS NULL AND resolved_round IS NULL",
            params![text, sql_time(at)?, current_round.map(i64::from), id.0, kind, item_id.0],
        )
        .map_err(|e| storage("resolve review item", e))?;
    if changed == 1 {
        Ok(())
    } else {
        Err(refused(format!(
            "{kind} item {item_id} changed before it could be resolved"
        )))
    }
}

/// Appends owner decisions, blockers, evidence, or approval to a feature.
pub(crate) fn record(db: &Path, p: ReviewRecordParams) -> Result<ReviewDetail, RpcError> {
    validate_feature_id(&p.feature_id)?;
    validate_record(&p.entry)?;
    let mut conn = open_db(db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| storage("begin record transaction", e))?;
    // Validate feature existence before any write in every variant.
    load_feature(&tx, &p.feature_id)?;
    let at = util::now();
    let at_sql = sql_time(at)?;
    match &p.entry {
        ReviewRecord::DecisionOpen { text } | ReviewRecord::BlockerOpen { text } => {
            let kind = if matches!(&p.entry, ReviewRecord::DecisionOpen { .. }) {
                "decision"
            } else {
                "blocker"
            };
            let opened_round = load_rounds(&tx, &p.feature_id)?
                .first()
                .map(|round| i64::from(round.round));
            let item_id = fresh_item_id();
            tx.execute(
                "INSERT INTO items(feature_id,kind,item_id,text,opened_at,opened_round) VALUES(?1,?2,?3,?4,?5,?6)",
                params![p.feature_id.0, kind, item_id.0, text, at_sql, opened_round],
            )
            .map_err(|e| storage("open review item", e))?;
        }
        ReviewRecord::DecisionResolve { item_id, text } => {
            resolve_item(&tx, &p.feature_id, "decision", item_id, text, at)?;
        }
        ReviewRecord::BlockerResolve { item_id, text } => {
            resolve_item(&tx, &p.feature_id, "blocker", item_id, text, at)?;
        }
        ReviewRecord::Evidence {
            round,
            tip,
            label,
            outcome,
            detail,
        } => {
            let selected = latest_for_round(&tx, &p.feature_id, *round)?;
            if selected.tip != *tip {
                return Err(refused(format!(
                    "evidence tip does not match feature {} round {round}",
                    p.feature_id
                )));
            }
            let item_id = fresh_item_id();
            tx.execute(
                "INSERT INTO evidence(feature_id,item_id,round,tip,label,outcome,detail,at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![p.feature_id.0, item_id.0, i64::from(*round), tip, label, evidence_outcome_db(*outcome), detail, at_sql],
            )
            .map_err(|e| storage("record evidence", e))?;
        }
        ReviewRecord::Approval {
            round,
            tip,
            outcome,
            text,
        } => {
            let current = load_rounds(&tx, &p.feature_id)?
                .into_iter()
                .next()
                .ok_or_else(|| refused(format!("feature {} has no review round", p.feature_id)))?;
            if current.round != *round || current.tip != *tip {
                return Err(refused(format!(
                    "approval must name the current round {} and its exact tip",
                    current.round
                )));
            }
            let previous = read_approval(&tx, &p.feature_id, &current)?;
            let active =
                previous.is_some_and(|approval| approval.outcome == ApprovalOutcome::Approve);
            match outcome {
                ApprovalOutcome::Approve if active => {
                    return Err(refused(
                        "the current round is already approved; withdraw first",
                    ));
                }
                ApprovalOutcome::Withdraw if !active => {
                    return Err(refused(
                        "there is no active approval for the current round to withdraw",
                    ));
                }
                _ => {}
            }
            let item_id = fresh_item_id();
            tx.execute(
                "INSERT INTO approvals(feature_id,item_id,round,tip,outcome,text,at) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![p.feature_id.0, item_id.0, i64::from(*round), tip, approval_outcome_db(*outcome), text, at_sql],
            )
            .map_err(|e| storage("record approval", e))?;
        }
    }
    update_timestamp(&tx, &p.feature_id, at)?;
    let detail = load_detail(&tx, &p.feature_id, None)?;
    tx.commit()
        .map_err(|e| storage("commit review record", e))?;
    Ok(detail)
}

fn evidence_outcome_db(outcome: EvidenceOutcome) -> &'static str {
    match outcome {
        EvidenceOutcome::Pass => "pass",
        EvidenceOutcome::Fail => "fail",
        EvidenceOutcome::Gap => "gap",
    }
}

fn approval_outcome_db(outcome: ApprovalOutcome) -> &'static str {
    match outcome {
        ApprovalOutcome::Approve => "approve",
        ApprovalOutcome::Withdraw => "withdraw",
    }
}

/// Explicitly binds or detaches a saved advisory Hunk session ID.
pub(crate) fn bind(db: &Path, p: ReviewBindParams) -> Result<ReviewSummary, RpcError> {
    validate_feature_id(&p.feature_id)?;
    validate_session_id(p.session_id.as_deref())?;
    let mut conn = open_db(db)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| storage("begin bind transaction", e))?;
    let at = util::now();
    let changed = tx
        .execute(
            "UPDATE features SET hunk_session_id=?1,updated_at=?2 WHERE feature_id=?3",
            params![p.session_id, sql_time(at)?, p.feature_id.0],
        )
        .map_err(|e| storage("bind Hunk session", e))?;
    if changed != 1 {
        return Err(refused(format!("unknown feature {}", p.feature_id)));
    }
    let summary = load_summary(&tx, &p.feature_id)?;
    tx.commit().map_err(|e| storage("commit Hunk binding", e))?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Barrier};
    use std::thread;

    const BASE: &str = "1111111111111111111111111111111111111111";
    const TIP1: &str = "2222222222222222222222222222222222222222";
    const TIP2: &str = "3333333333333333333333333333333333333333";
    const TIP3: &str = "5555555555555555555555555555555555555555";

    struct Fixture {
        _dir: tempfile::TempDir,
        db: PathBuf,
        repo: PathBuf,
        jj: Jj,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".jj/repo")).unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let script = dir.path().join("fake-jj");
        std::fs::write(
            &script,
            r##"#!/bin/sh
if [ -n "$FAKE_JJ_LOG" ]; then printf '%s\n' "$*" >> "$FAKE_JJ_LOG"; fi
case " $* " in
  *" root --ignore-working-copy "*) pwd; exit 0 ;;
  *" git root "*) printf '%s\n' "$PWD/.git"; exit 0 ;;
  *" util snapshot "*) exit 0 ;;
  *" log --no-graph -r "*)
    previous=
    id=
    for arg do
      if [ "$previous" = "-r" ]; then id="$arg"; fi
      previous="$arg"
    done
    case "$id" in
      @) printf '%s\n' "${FAKE_CURRENT_TIP:-2222222222222222222222222222222222222222}" ;;
      *..*)
        base=${id%%..*}
        tip=${id#*..}
        case "$FAKE_LINEAGE" in
          merge) printf '%s false %s 4444444444444444444444444444444444444444\n' "$tip" "$base" ;;
          conflict) printf '%s true %s\n' "$tip" "$base" ;;
          *) printf '%s false %s\n' "$tip" "$base" ;;
        esac ;;
      *) printf '%s false\n' "$id" ;;
    esac
    exit 0 ;;
  *" diff --from "*) printf 'M\nA\n'; exit 0 ;;
  *) printf 'unexpected fake jj invocation: %s\n' "$*" >&2; exit 2 ;;
esac
"##,
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&script, permissions).unwrap();
        Fixture {
            _dir: dir,
            db: state.join("reviews.db"),
            repo,
            jj: Jj {
                program: script,
                env: Vec::new(),
            },
        }
    }

    fn create_feature(f: &Fixture) -> ReviewSummary {
        create(
            &f.db,
            &f.jj,
            ReviewCreateParams {
                repo_dir: f.repo.to_string_lossy().into_owned(),
                title: "  Token refresh  ".into(),
            },
        )
        .unwrap()
    }

    fn publish_round(f: &Fixture, id: &FeatureId, expected: Option<u32>, tip: &str) -> ReviewRound {
        publish(
            &f.db,
            &f.jj,
            ReviewPublishParams {
                feature_id: id.clone(),
                expected_round: expected,
                base: BASE.into(),
                tip: tip.into(),
                summary: format!("Changes for tip {tip}"),
            },
        )
        .unwrap()
    }

    fn managed_context(f: &Fixture) -> ReviewManagement {
        use demi_protocol::ids::{AgentId, WorkspaceId};

        ReviewManagement {
            lead_id: AgentId::from("01ARZ3NDEKTSV4RRFFQ69G5FAV"),
            lead_name: "project-lead".into(),
            workspace_id: WorkspaceId::from("01arz3ndektsv4rrffq69g5fav"),
            workspace_name: "demi-project-lead".into(),
            workspace_root: f.repo.to_string_lossy().into_owned(),
            pinned_base: BASE.into(),
        }
    }

    fn lead_params(
        feature_id: Option<FeatureId>,
        title: Option<&str>,
        expected_round: Option<u32>,
        tip: &str,
    ) -> ReviewLeadPublishParams {
        ReviewLeadPublishParams {
            title: title.map(str::to_owned),
            feature_id,
            expected_round,
            base: BASE.into(),
            tip: tip.into(),
            summary: format!("Managed handoff at {tip}"),
        }
    }

    fn fake_jj_at_tip(f: &Fixture, tip: &str, log: Option<&Path>, lineage: Option<&str>) -> Jj {
        let mut jj = f.jj.clone();
        jj.env.push(("FAKE_CURRENT_TIP".into(), tip.into()));
        if let Some(log) = log {
            jj.env
                .push(("FAKE_JJ_LOG".into(), log.to_string_lossy().into_owned()));
        }
        if let Some(lineage) = lineage {
            jj.env.push(("FAKE_LINEAGE".into(), lineage.into()));
        }
        jj
    }

    fn record_entry(f: &Fixture, id: &FeatureId, entry: ReviewRecord) -> ReviewDetail {
        record(
            &f.db,
            ReviewRecordParams {
                feature_id: id.clone(),
                entry,
            },
        )
        .unwrap()
    }

    fn call_error<T>(result: ReviewResult<T>, code: i64) -> RpcError {
        let error = result.err().expect("operation should fail");
        assert_eq!(error.code, code, "{}", error.message);
        error
    }

    #[test]
    fn managed_handoff_binds_only_once_checkpoints_and_requires_pinned_lineage() {
        let f = fixture();
        let managed = managed_context(&f);
        let external = create_feature(&f);
        let calls = f._dir.path().join("jj-calls.log");
        let jj = fake_jj_at_tip(&f, TIP1, Some(&calls), None);

        let error = call_error(
            lead_publish(
                &f.db,
                &jj,
                lead_params(Some(external.feature_id.clone()), None, None, TIP1),
                managed.clone(),
                util::now(),
            ),
            RpcError::REFUSED,
        );
        assert!(error.message.contains("already bound"));
        assert!(!calls.exists(), "reject a manual feature before jj effects");

        let first_verified_at = util::now();
        let first = lead_publish(
            &f.db,
            &jj,
            lead_params(None, Some("Managed token refresh"), None, TIP1),
            managed.clone(),
            first_verified_at,
        )
        .unwrap();
        assert_eq!(first.round.round, 1);
        assert_eq!(first.round.files_changed, 2);
        assert_eq!(first.managed, managed);
        assert_eq!(
            first.round.managed_evidence,
            Some(ManagedPublishEvidence {
                descendant_agents: 0,
                descendant_workspaces: 0,
                verified_at: first_verified_at,
            })
        );
        let calls_text = std::fs::read_to_string(&calls).unwrap();
        let snapshot = calls_text.find("util snapshot").unwrap();
        let current = calls_text.find("log --no-graph -r @").unwrap();
        assert!(snapshot < current, "snapshot must precede resolving @");

        let detail = get(
            &f.db,
            ReviewGetParams {
                feature_id: first.feature_id.clone(),
                round: None,
            },
        )
        .unwrap();
        assert_eq!(detail.feature.managed, Some(managed.clone()));
        assert_eq!(detail.rounds.len(), 1);
        assert_eq!(
            detail.rounds[0].managed_evidence,
            first.round.managed_evidence
        );

        let owner_publish = publish_checked(
            &f.db,
            &jj,
            ReviewPublishParams {
                feature_id: external.feature_id.clone(),
                expected_round: None,
                base: BASE.into(),
                tip: TIP1.into(),
                summary: "Manual publish from a managed root".into(),
            },
            std::slice::from_ref(&f.repo),
        );
        let error = call_error(owner_publish, RpcError::REFUSED);
        assert!(error.message.contains("registered managed workspace"));

        let jj2 = fake_jj_at_tip(&f, TIP2, Some(&calls), None);
        let second = lead_publish(
            &f.db,
            &jj2,
            lead_params(Some(first.feature_id.clone()), None, Some(1), TIP2),
            managed.clone(),
            util::now(),
        )
        .unwrap();
        assert_eq!(second.round.round, 2);
        assert_eq!(second.managed, managed);

        let bound_owner_publish = publish_checked(
            &f.db,
            &jj2,
            ReviewPublishParams {
                feature_id: first.feature_id.clone(),
                expected_round: Some(2),
                base: BASE.into(),
                tip: TIP1.into(),
                summary: "Attempt to bypass the lead handoff".into(),
            },
            &[],
        );
        assert!(
            call_error(bound_owner_publish, RpcError::REFUSED)
                .message
                .contains("managed project lead")
        );
        let approved = record(
            &f.db,
            ReviewRecordParams {
                feature_id: first.feature_id.clone(),
                entry: ReviewRecord::Approval {
                    round: 2,
                    tip: TIP2.into(),
                    outcome: ApprovalOutcome::Approve,
                    text: "Reviewed by the owner".into(),
                },
            },
        )
        .unwrap();
        assert_eq!(approved.approval.unwrap().outcome, ApprovalOutcome::Approve);

        let stale = lead_publish(
            &f.db,
            &jj2,
            lead_params(Some(first.feature_id.clone()), None, Some(1), TIP2),
            managed.clone(),
            util::now(),
        );
        assert!(
            call_error(stale, RpcError::REFUSED)
                .message
                .contains("stale managed review round")
        );

        let merged_jj = fake_jj_at_tip(&f, TIP3, Some(&calls), Some("merge"));
        let merge = lead_publish(
            &f.db,
            &merged_jj,
            lead_params(Some(first.feature_id.clone()), None, Some(2), TIP3),
            managed.clone(),
            util::now(),
        );
        assert!(
            call_error(merge, RpcError::REFUSED)
                .message
                .contains("linear conflict-free lineage")
        );
        let current = get(
            &f.db,
            ReviewGetParams {
                feature_id: first.feature_id,
                round: None,
            },
        )
        .unwrap();
        assert_eq!(current.rounds.len(), 2, "failed lineage must not publish");
    }

    #[test]
    fn history_evidence_decisions_and_approval_are_round_scoped() {
        let f = fixture();
        let created = create_feature(&f);
        assert_eq!(created.title, "Token refresh");
        assert_eq!(created.current_round, None);

        let first = publish_round(&f, &created.feature_id, None, TIP1);
        assert_eq!(first.round, 1);
        assert_eq!(first.files_changed, 2);
        let opened = record_entry(
            &f,
            &created.feature_id,
            ReviewRecord::DecisionOpen {
                text: "Can retry cross accounts?".into(),
            },
        );
        let item_id = opened.decisions[0].item_id.clone();
        let with_evidence = record_entry(
            &f,
            &created.feature_id,
            ReviewRecord::Evidence {
                round: 1,
                tip: TIP1.into(),
                label: "CLI smoke".into(),
                outcome: EvidenceOutcome::Pass,
                detail: "DEMI fake-harness command passed.".into(),
            },
        );
        assert_eq!(with_evidence.evidence.len(), 1);
        record_entry(
            &f,
            &created.feature_id,
            ReviewRecord::Approval {
                round: 1,
                tip: TIP1.into(),
                outcome: ApprovalOutcome::Approve,
                text: "Reviewed the exact endpoints.".into(),
            },
        );

        let second = publish_round(&f, &created.feature_id, Some(1), TIP2);
        assert_eq!(second.round, 2);
        let current = get(
            &f.db,
            ReviewGetParams {
                feature_id: created.feature_id.clone(),
                round: None,
            },
        )
        .unwrap();
        assert_eq!(current.feature.current_evidence, EvidenceCounts::default());
        assert_eq!(current.feature.current_approval, None);
        assert_eq!(current.decisions.len(), 1);
        assert_eq!(current.decisions[0].item_id, item_id);
        assert_eq!(current.selected_round.unwrap().round, 2);

        let historical = get(
            &f.db,
            ReviewGetParams {
                feature_id: created.feature_id.clone(),
                round: Some(1),
            },
        )
        .unwrap();
        assert_eq!(historical.feature.current_round.unwrap().round, 2);
        assert_eq!(historical.selected_round.unwrap().round, 1);
        assert_eq!(historical.evidence.len(), 1);
        assert_eq!(
            historical.approval.unwrap().outcome,
            ApprovalOutcome::Approve
        );

        call_error(
            record(
                &f.db,
                ReviewRecordParams {
                    feature_id: created.feature_id.clone(),
                    entry: ReviewRecord::Evidence {
                        round: 2,
                        tip: TIP1.into(),
                        label: "Wrong round tip".into(),
                        outcome: EvidenceOutcome::Pass,
                        detail: "This must not be attached to round two.".into(),
                    },
                },
            ),
            RpcError::REFUSED,
        );
        call_error(
            publish(
                &f.db,
                &f.jj,
                ReviewPublishParams {
                    feature_id: created.feature_id.clone(),
                    expected_round: Some(2),
                    base: BASE.into(),
                    tip: TIP2.into(),
                    summary: "Do not publish the same current pair twice.".into(),
                },
            ),
            RpcError::REFUSED,
        );

        let historical_append = record_entry(
            &f,
            &created.feature_id,
            ReviewRecord::Evidence {
                round: 1,
                tip: TIP1.into(),
                label: "Retry of CLI smoke".into(),
                outcome: EvidenceOutcome::Gap,
                detail: "No real terminal was available.".into(),
            },
        );
        assert_eq!(
            historical_append.feature.current_evidence,
            EvidenceCounts::default()
        );
        let historical = get(
            &f.db,
            ReviewGetParams {
                feature_id: created.feature_id,
                round: Some(1),
            },
        )
        .unwrap();
        assert_eq!(historical.evidence.len(), 2);
        assert_eq!(historical.evidence[0].outcome, EvidenceOutcome::Gap);
    }

    #[test]
    fn item_resolution_and_approval_transitions_are_guarded() {
        let f = fixture();
        let feature = create_feature(&f);
        let round = publish_round(&f, &feature.feature_id, None, TIP1);
        let detail = record_entry(
            &f,
            &feature.feature_id,
            ReviewRecord::BlockerOpen {
                text: "Cover sign-out.".into(),
            },
        );
        let item_id = detail.blockers[0].item_id.clone();
        let resolved = record_entry(
            &f,
            &feature.feature_id,
            ReviewRecord::BlockerResolve {
                item_id: item_id.clone(),
                text: "Covered in test 14.".into(),
            },
        );
        assert_eq!(
            resolved.blockers[0].resolution.as_ref().unwrap().round,
            Some(1)
        );
        call_error(
            record(
                &f.db,
                ReviewRecordParams {
                    feature_id: feature.feature_id.clone(),
                    entry: ReviewRecord::BlockerResolve {
                        item_id,
                        text: "Do not rewrite a resolution.".into(),
                    },
                },
            ),
            RpcError::REFUSED,
        );

        let approved = record_entry(
            &f,
            &feature.feature_id,
            ReviewRecord::Approval {
                round: round.round,
                tip: TIP1.into(),
                outcome: ApprovalOutcome::Approve,
                text: "Looks good.".into(),
            },
        );
        assert_eq!(approved.approval.unwrap().outcome, ApprovalOutcome::Approve);
        call_error(
            record(
                &f.db,
                ReviewRecordParams {
                    feature_id: feature.feature_id.clone(),
                    entry: ReviewRecord::Approval {
                        round: 1,
                        tip: TIP1.into(),
                        outcome: ApprovalOutcome::Approve,
                        text: "Repeated approval.".into(),
                    },
                },
            ),
            RpcError::REFUSED,
        );
        let withdrawn = record_entry(
            &f,
            &feature.feature_id,
            ReviewRecord::Approval {
                round: 1,
                tip: TIP1.into(),
                outcome: ApprovalOutcome::Withdraw,
                text: "A concern needs follow-up.".into(),
            },
        );
        assert_eq!(
            withdrawn.approval.unwrap().outcome,
            ApprovalOutcome::Withdraw
        );
        call_error(
            record(
                &f.db,
                ReviewRecordParams {
                    feature_id: feature.feature_id,
                    entry: ReviewRecord::Approval {
                        round: 1,
                        tip: TIP1.into(),
                        outcome: ApprovalOutcome::Withdraw,
                        text: "Repeated withdrawal.".into(),
                    },
                },
            ),
            RpcError::REFUSED,
        );
    }

    #[test]
    fn expected_round_check_serializes_concurrent_publishers() {
        let f = fixture();
        let feature = create_feature(&f);
        let barrier = Arc::new(Barrier::new(3));
        let mut workers = Vec::new();
        for tip in [TIP1.to_owned(), TIP2.to_owned()] {
            let db = f.db.clone();
            let jj = f.jj.clone();
            let id = feature.feature_id.clone();
            let barrier = barrier.clone();
            workers.push(thread::spawn(move || {
                barrier.wait();
                publish(
                    &db,
                    &jj,
                    ReviewPublishParams {
                        feature_id: id,
                        expected_round: None,
                        base: BASE.into(),
                        tip,
                        summary: "Concurrent first round.".into(),
                    },
                )
            }));
        }
        barrier.wait();
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|r| r.is_err()).count(), 1);
        let error = results.into_iter().find_map(Result::err).unwrap();
        assert_eq!(error.code, RpcError::REFUSED);
        let rounds = get(
            &f.db,
            ReviewGetParams {
                feature_id: feature.feature_id,
                round: None,
            },
        )
        .unwrap()
        .rounds;
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].round, 1);
    }

    #[test]
    fn cheap_validation_precedes_jj_and_database_open() {
        let f = fixture();
        let error = create(
            &f.db,
            &f.jj,
            ReviewCreateParams {
                repo_dir: "relative/path".into(),
                title: "  \n".into(),
            },
        )
        .unwrap_err();
        assert_eq!(error.code, RpcError::INVALID_PARAMS);
        assert!(!f.db.exists());
        let error = bind(
            &f.db,
            ReviewBindParams {
                feature_id: FeatureId("bad".into()),
                session_id: Some("-ambiguous".into()),
            },
        )
        .unwrap_err();
        assert_eq!(error.code, RpcError::INVALID_PARAMS);
        assert!(!f.db.exists());
    }

    #[test]
    fn bind_is_advisory_and_read_operations_do_not_touch_updated_at() {
        let f = fixture();
        let feature = create_feature(&f);
        let before = get(
            &f.db,
            ReviewGetParams {
                feature_id: feature.feature_id.clone(),
                round: None,
            },
        )
        .unwrap();
        assert_eq!(before.selected_round, None);
        assert!(before.evidence.is_empty());
        let bound = bind(
            &f.db,
            ReviewBindParams {
                feature_id: feature.feature_id.clone(),
                session_id: Some("session-abc".into()),
            },
        )
        .unwrap();
        assert_eq!(bound.hunk_session_id.as_deref(), Some("session-abc"));
        assert!(bound.updated_at >= before.feature.updated_at);
        let read_again = list(&f.db).unwrap();
        assert_eq!(read_again.len(), 1);
        assert_eq!(read_again[0].updated_at, bound.updated_at);
        let detached = bind(
            &f.db,
            ReviewBindParams {
                feature_id: feature.feature_id.clone(),
                session_id: None,
            },
        )
        .unwrap();
        assert_eq!(detached.hunk_session_id, None);
        call_error(
            bind(
                &f.db,
                ReviewBindParams {
                    feature_id: feature.feature_id,
                    session_id: Some("bad session".into()),
                },
            ),
            RpcError::INVALID_PARAMS,
        );
    }

    #[test]
    fn concurrent_first_reads_share_one_schema_initialization() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("reviews.db");
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    barrier.wait();
                    assert!(list(&db).unwrap().is_empty());
                });
            }
        });
    }

    #[test]
    fn unknown_schema_version_is_refused_without_resetting_it() {
        let f = fixture();
        let conn = Connection::open(&f.db).unwrap();
        conn.pragma_update(None, "user_version", 77).unwrap();
        drop(conn);
        let error = list(&f.db).unwrap_err();
        assert_eq!(error.code, RpcError::REFUSED);
        let conn = Connection::open(&f.db).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 77);
    }
}
