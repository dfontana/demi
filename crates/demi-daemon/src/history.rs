//! Query-time replay only: no historical transcript cache or replay tasks.
//! One launch is reduced at a time, reading records incrementally. Only the
//! selected page survives between launches. Harness formats stay in Driver.

use std::path::{Path, PathBuf};

use demi_adapters::driver::{Driver, Output};
use demi_protocol::daemon::TranscriptResult;
use demi_protocol::event::{AgentEvent, EventEnvelope, TranscriptEntry};
use demi_protocol::history::{TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, Timestamp};
use demi_protocol::transcript::Transcript;

use crate::daemon::Daemon;
use crate::journal::{self, Dir};
use crate::registry::AgentRecord;
use crate::util::{Result, ctx};

pub(crate) const DEFAULT_LIMIT: usize = 200;

pub(crate) type Selected = Vec<(TranscriptPosition, TranscriptEntry)>;

/// A live actor's launch, served from its in-memory transcript (the same
/// reducer up to its processed seq), so its log is never decoded here.
#[derive(Debug)]
pub(crate) struct Live {
    pub launch: u32,
    pub cursor: Option<Cursor>,
    pub page: Selected,
}

/// Up to `want` entries of one launch ending before `before`, chronological.
pub(crate) fn select(
    entries: &[TranscriptEntry],
    launch: u32,
    before: Option<TranscriptPosition>,
    want: usize,
) -> Selected {
    let end = match before {
        Some(b) if launch > b.launch => 0,
        Some(b) if launch == b.launch => b.index.min(entries.len()),
        _ => entries.len(),
    };
    (end.saturating_sub(want)..end)
        .map(|index| (TranscriptPosition { launch, index }, entries[index].clone()))
        .collect()
}

struct Reduced {
    transcript: Transcript,
    cursor: Option<Cursor>,
}

/// What a logged record decoded to, at its cursor.
#[allow(clippy::large_enum_variant)]
enum Step {
    /// A harness snapshot; its event is `AgentEvent::Hydrated`.
    Hydrated(Vec<TranscriptEntry>),
    Event(AgentEvent),
}

/// Decodes one launch log in order, exactly as the actor does, cursors
/// included. A `finished` launch also gets the driver's closing events.
/// `f` returns false to stop. Ok(false): the log is missing.
fn walk(
    path: &Path,
    mut driver: Box<dyn Driver>,
    n: u32,
    finished: bool,
    mut f: impl FnMut(Cursor, Timestamp, Step) -> bool,
) -> Result<bool> {
    let records = match journal::records(path) {
        Ok(records) => records,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("history {}: {e}", path.display())),
    };
    let mut last: Option<Cursor> = None;
    let mut last_seq = 0;
    let mut last_at = Timestamp(0);
    for record in records {
        let r = record.map_err(ctx("history read"))?;
        // Snapshots first in their record, as in the actor.
        let mut steps = Vec::new();
        let mut events = Vec::new();
        match r.dir {
            Dir::Out | Dir::Oversized { .. } => {
                let outputs = match r.dir {
                    Dir::Oversized { bytes } => driver.decode_oversized(&r.body, bytes, r.at),
                    _ => driver.decode(&r.body, r.at),
                };
                for output in outputs {
                    match output {
                        Output::Event(e) => events.push(Step::Event(e)),
                        Output::Hydrated(Ok(h)) => steps.push(Step::Hydrated(h)),
                        Output::Hydrated(Err(_))
                        | Output::Probed
                        | Output::TurnEnded
                        | Output::QueueCleared { .. }
                        | Output::Settled(_)
                        | Output::Accepted { .. }
                        | Output::Control { .. } => {}
                    }
                }
            }
            Dir::In => events.extend(
                driver
                    .decode_input(&r.body, r.at)
                    .into_iter()
                    .map(Step::Event),
            ),
            Dir::Tick => events.extend(driver.expire(r.at).into_iter().map(Step::Event)),
        }
        steps.append(&mut events);
        for (idx, step) in steps.into_iter().enumerate() {
            let cursor = Cursor {
                launch: n,
                seq: r.seq,
                idx: idx as u32,
            };
            last = Some(cursor);
            if !f(cursor, r.at, step) {
                return Ok(true);
            }
        }
        last_seq = r.seq;
        last_at = r.at;
    }
    if finished {
        for e in driver.finish() {
            let idx = last.filter(|c| c.seq == last_seq).map_or(0, |c| c.idx + 1);
            let cursor = Cursor {
                launch: n,
                seq: last_seq,
                idx,
            };
            last = Some(cursor);
            if !f(cursor, last_at, Step::Event(e)) {
                break;
            }
        }
    }
    Ok(true)
}

fn replay(path: &Path, driver: Box<dyn Driver>, n: u32) -> Result<Option<Reduced>> {
    let mut reduced = Reduced {
        transcript: Transcript::default(),
        cursor: None,
    };
    let found = walk(path, driver, n, true, |cursor, at, step| {
        match step {
            Step::Hydrated(h) => {
                for e in h {
                    reduced.transcript.apply(e.at, &e.update);
                }
            }
            Step::Event(AgentEvent::Update(u)) => reduced.transcript.apply(at, &u),
            Step::Event(_) => {}
        }
        reduced.cursor = Some(cursor);
        true
    })?;
    Ok(found.then_some(reduced))
}

/// Builds the log path and the launch-configured reducer used for one history
/// launch. The caller still owns replay/finished-launch policy.
fn launch_driver(
    d: &Daemon,
    rec: &AgentRecord,
    agent_dir: &Path,
    launch: u32,
) -> (PathBuf, Box<dyn Driver>) {
    let mut driver = d
        .cfg
        .harness
        .driver(rec.id.clone(), launch, rec.cwd.clone());
    driver.set_rate_limit_patterns(&d.cfg.rate_limit.patterns);
    let path = agent_dir.join(crate::paths::events_log(launch));
    (path, driver)
}

/// Streams the agent's events after `since` from its launch logs, for a
/// subscriber the ring no longer covers. The latest launch counts as
/// finished once its live reader is gone. `f` returns false to stop. Ok(false):
/// a log that had records is gone (pruned), so the events can't be served.
pub(crate) fn events_after(
    d: &Daemon,
    rec: &AgentRecord,
    since: Cursor,
    mut f: impl FnMut(EventEnvelope) -> bool,
) -> Result<bool> {
    let dir = d.cfg.paths.agent_dir(&rec.id);
    let launches = d.reg.launches(&rec.id)?;
    let latest = launches.last().map_or(0, |l| l.n);
    let mut open = true;
    for launch in launches.into_iter().filter(|l| l.n >= since.launch) {
        let live = d
            .existing_handle(&rec.id)
            .is_some_and(|handle| handle.rpc_live());
        let finished = launch.exit.is_some() || launch.n < latest || !live;
        let (path, driver) = launch_driver(d, rec, &dir, launch.n);
        let found = walk(&path, driver, launch.n, finished, |cursor, at, step| {
            if cursor <= since {
                return true;
            }
            let event = match step {
                Step::Hydrated(_) => AgentEvent::Hydrated,
                Step::Event(e) => e,
            };
            open = f(EventEnvelope {
                agent_id: rec.id.clone(),
                cursor,
                at,
                event,
            });
            open
        })?;
        // A launch that never logged a record loses nothing.
        if !found && launch.last_seq > 0 {
            return Ok(false);
        }
        if !open {
            break;
        }
    }
    Ok(true)
}

/// `limit` is validated by the caller. Finished launches are reduced from
/// disk; a live launch comes from its actor and is never re-read.
pub(crate) fn page(
    d: &Daemon,
    rec: AgentRecord,
    before: Option<TranscriptPosition>,
    limit: usize,
    live: Option<Live>,
) -> Result<TranscriptPage> {
    let mut selected = Selected::new();
    let mut cursor = None;
    let mut done = false;
    let mut newest = u32::MAX;
    if let Some(l) = live {
        cursor = l.cursor;
        selected = l.page;
        done = selected.len() > limit;
        newest = l.launch;
    }
    let mut unavailable = Vec::new();
    for launch in d.reg.launches(&rec.id)?.into_iter().rev() {
        if done {
            break;
        }
        if launch.n >= newest {
            continue;
        }
        let agent_dir = d.cfg.paths.agent_dir(&rec.id);
        let (path, driver) = launch_driver(d, &rec, &agent_dir, launch.n);
        let Some(reduced) = replay(&path, driver, launch.n)? else {
            unavailable.push(launch.n);
            continue;
        };
        if cursor.is_none() {
            cursor = reduced.cursor;
        }
        let mut older = select(
            reduced.transcript.entries(),
            launch.n,
            before,
            limit + 1 - selected.len(),
        );
        older.append(&mut selected);
        selected = older;
        done = selected.len() > limit;
    }
    let more = selected.len() > limit;
    if more {
        selected.remove(0);
    }
    let before = more.then(|| selected[0].0);
    Ok(TranscriptPage {
        transcript: TranscriptResult {
            entries: selected.into_iter().map(|(_, e)| e).collect(),
            cursor,
        },
        before,
        unavailable_launches: unavailable,
    })
}

/// Delete only the known per-launch artifacts, never a directory or a
/// harness session. Unknown files, attach records and shim.lock are retained.
pub(crate) fn prune_launch(dir: &Path, n: u32) -> Result<()> {
    for name in [
        crate::paths::events_log(n),
        crate::paths::stderr_log(n),
        crate::paths::exit_json(n),
        crate::paths::launch_json(n),
    ] {
        match std::fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("prune log: {e}")),
        }
    }
    Ok(())
}

pub(crate) fn sweep(d: &Daemon, at: Timestamp) -> Result<()> {
    let age = u64::from(d.cfg.logs.retention_days) * 86_400_000;
    if at.0 < age {
        return Ok(());
    }
    for (id, n) in d.reg.expired_logs(Timestamp(at.0 - age))? {
        if protected(d, &id)? {
            continue;
        }
        prune_launch(&d.cfg.paths.agent_dir(&id), n)?;
    }
    Ok(())
}

pub(crate) fn protected(d: &Daemon, id: &AgentId) -> Result<bool> {
    Ok(d.writer_busy(id)? || d.reg.lease(id)?.is_some_and(|l| l.active()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use demi_adapters::driver::Harness;
    use demi_adapters::pi::PiHarness;
    use serde_json::json;

    /// A queue receipt has no event of its own, but still anchors synthetic
    /// closes; a full hydration retains its own cursor before those.
    #[test]
    fn full_hydration_and_queue_receipt_keep_synthetic_close_cursors() {
        let dir = tempfile::tempdir().unwrap();
        let harness = PiHarness::from_env(dir.path()).unwrap();
        let driver = || harness.driver(AgentId::from("a"), 1, dir.path().to_owned());
        let records = [
            (
                'o',
                json!({"type":"tool_execution_start", "toolCallId":"t", "toolName":"bash", "args":{}}),
            ),
            (
                'o',
                json!({"type":"extension_ui_request", "id":"q", "method":"select", "title":"Pick", "options":["a"]}),
            ),
            ('i', json!({"type":"get_entries", "id":"d1"})),
            (
                'o',
                json!({"type":"response", "id":"d1", "command":"get_entries", "success":true,
                "data":{"entries":[], "leafId":null}}),
            ),
            (
                'o',
                json!({"type":"response", "id":"d2", "command":"clear_queue", "success":true,
                "data":{"steering":["queued"], "followUp":[]}}),
            ),
        ];
        let log = dir.path().join("events.1.log");
        let text: String = records
            .iter()
            .enumerate()
            .map(|(i, (direction, body))| format!("{}\t{direction}\t{}\t{body}\n", i + 1, i + 1))
            .collect();
        std::fs::write(&log, text).unwrap();
        let mut marker = None;
        let mut closes = Vec::new();
        walk(&log, driver(), 1, true, |cursor, _, step| {
            match step {
                Step::Hydrated(h) => {
                    assert!(h.is_empty(), "an empty session");
                    marker = Some(cursor);
                }
                Step::Event(e) if cursor.seq == 5 => closes.push((cursor, e)),
                _ => {}
            }
            true
        })
        .unwrap();
        assert_eq!(
            marker,
            Some(Cursor {
                launch: 1,
                seq: 4,
                idx: 0
            })
        );
        assert_eq!(
            closes.len(),
            2,
            "open tool and request close, receipt is not an event"
        );
        for (idx, (cursor, _)) in closes.iter().enumerate() {
            assert_eq!(
                *cursor,
                Cursor {
                    launch: 1,
                    seq: 5,
                    idx: idx as u32
                }
            );
        }
        let reduced = replay(&log, driver(), 1).unwrap().unwrap();
        assert_eq!(reduced.cursor, Some(closes.last().unwrap().0));
    }

    /// A logged snapshot is one `hydrated` event, first in its record, with
    /// the cursor the actor gives it; the reducer applies its entries.
    #[test]
    fn a_logged_snapshot_is_a_hydrated_event_at_its_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let harness = PiHarness::from_env(dir.path()).unwrap();
        let driver = || harness.driver(AgentId::from("a"), 1, dir.path().to_owned());
        let request = json!({"id": "d1", "type": "get_entries"});
        let reply = json!({"type": "response", "command": "get_entries", "id": "d1",
            "success": true, "data": {"entries": [{"type": "message", "id": "e1",
            "parentId": null, "message": {"role": "user", "content": "hi"}}], "leafId": "e1"}});
        let log = dir.path().join("events.1.log");
        std::fs::write(
            &log,
            format!("1\ti\t1\t{request}\nmalformed\n2\to\t2\t{reply}\n3\to\t3\ttorn"),
        )
        .unwrap();
        let mut events = Vec::new();
        let found = walk(&log, driver(), 1, false, |c, _, step| {
            events.push((c, matches!(step, Step::Hydrated(_))));
            true
        });
        assert!(found.unwrap());
        let at = Cursor {
            launch: 1,
            seq: 2,
            idx: 0,
        };
        assert_eq!(events, [(at, true)]);
        let reduced = replay(&log, driver(), 1).unwrap().unwrap();
        assert_eq!(reduced.cursor, Some(at));
        assert_eq!(reduced.transcript.entries().len(), 1);
    }

    #[test]
    fn walk_keeps_missing_and_io_error_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let harness = PiHarness::from_env(dir.path()).unwrap();
        let driver = || harness.driver(AgentId::from("a"), 1, dir.path().to_owned());

        let missing = dir.path().join("missing.log");
        assert!(!walk(&missing, driver(), 1, false, |_, _, _| true).unwrap());

        let invalid = std::path::Path::new("\0");
        let error = walk(invalid, driver(), 1, false, |_, _, _| true).unwrap_err();
        assert!(error.starts_with("history "), "{error}");

        let error = walk(dir.path(), driver(), 1, false, |_, _, _| true).unwrap_err();
        assert!(error.starts_with("history read: "), "{error}");
    }
}
