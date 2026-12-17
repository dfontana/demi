//! Query-time replay only: no historical transcript cache or replay tasks.
//! One launch is reduced at a time, reading records incrementally. Only the
//! selected page survives between launches. Harness formats stay in Driver.

use std::path::{Path, PathBuf};

use demi_adapters::driver::Driver;
use demi_protocol::agent::SessionRef;
use demi_protocol::conversation::{PriorSessions, PriorSessionsParams};
use demi_protocol::daemon::TranscriptResult;
use demi_protocol::event::{AgentEvent, EventEnvelope, TranscriptEntry};
use demi_protocol::history::{TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, Timestamp};
use demi_protocol::transcript::Transcript;

use crate::daemon::Daemon;
use crate::journal;
use crate::record::{self, Decoded, Display, Step};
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
    incomplete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coverage {
    Missing,
    Incomplete,
    Complete,
}

/// Decode one launch log in order with the actor's cursors. A finished
/// launch also gets the driver's closing events. A gap fences later proof,
/// not display of the records that remain. `f` returns false to stop early.
fn walk(
    path: &Path,
    mut driver: Box<dyn Driver>,
    n: u32,
    finished_last_seq: Option<u64>,
    mut f: impl FnMut(Cursor, Timestamp, Step) -> bool,
) -> Result<Coverage> {
    let records = match journal::records(path) {
        Ok(records) => records,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Coverage::Missing),
        Err(e) => return Err(format!("history {}: {e}", path.display())),
    };
    let mut coverage = Coverage::Complete;
    let mut last: Option<Cursor> = None;
    let mut last_seq = 0u64;
    let mut last_at = Timestamp(0);
    for record in records {
        let r = record.map_err(ctx("history read"))?;
        if coverage == Coverage::Complete && last_seq.checked_add(1) != Some(r.seq) {
            driver.history_gap();
            coverage = Coverage::Incomplete;
        }
        let display = match record::decode(driver.as_mut(), &r) {
            Decoded::Events(events) => Display::events(events),
            Decoded::Stdout(outputs) => {
                let mut display = Display::default();
                for output in outputs {
                    // Only the actor handles live effects.
                    display.observe(output);
                }
                display
            }
        };
        for (cursor, step) in record::indexed(n, r.seq, None, display.steps()) {
            last = Some(cursor);
            if !f(cursor, r.at, step) {
                return Ok(coverage);
            }
        }
        last_seq = r.seq;
        last_at = r.at;
    }
    if let Some(expected) = finished_last_seq {
        // The registry checkpoint is a lower bound: a crash may have
        // left more complete records on disk, but not fewer.
        if coverage == Coverage::Complete && last_seq < expected {
            driver.history_gap();
            coverage = Coverage::Incomplete;
        }
        for (cursor, e) in record::indexed(n, last_seq, last, driver.finish()) {
            if !f(cursor, last_at, Step::Event(e)) {
                break;
            }
        }
    }
    Ok(coverage)
}

fn replay(path: &Path, driver: Box<dyn Driver>, n: u32, last_seq: u64) -> Result<Option<Reduced>> {
    let mut reduced = Reduced {
        transcript: Transcript::default(),
        cursor: None,
        incomplete: false,
    };
    let coverage = walk(path, driver, n, Some(last_seq), |cursor, at, step| {
        match step {
            Step::Hydrated(h) => {
                for e in h {
                    reduced.transcript.apply(e.at, &e.update);
                }
            }
            Step::Event(AgentEvent::Update(u)) => {
                reduced.transcript.apply(at, &u);
            }
            Step::Event(_) => {}
        }
        reduced.cursor = Some(cursor);
        true
    })?;
    reduced.incomplete = coverage == Coverage::Incomplete;
    Ok((coverage != Coverage::Missing).then_some(reduced))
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
/// events aren't exhaustive because a required journal is missing or incomplete.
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
        let coverage = walk(
            &path,
            driver,
            launch.n,
            finished.then_some(launch.last_seq),
            |cursor, at, step| {
                if cursor <= since {
                    return true;
                }
                open = f(EventEnvelope {
                    agent_id: rec.id.clone(),
                    cursor,
                    at,
                    event: step.into_event(),
                });
                open
            },
        )?;
        // A missing launch that never logged a record loses nothing.
        if coverage == Coverage::Incomplete
            || (coverage == Coverage::Missing && launch.last_seq > 0)
        {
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
    let current = d.reg.conversation(&rec.id)?;
    let live = live.filter(|l| l.launch >= current.first_launch && l.launch <= current.launch);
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
        if launch.n < current.first_launch {
            break;
        }
        if launch.n > current.launch || launch.n >= newest {
            continue;
        }
        let agent_dir = d.cfg.paths.agent_dir(&rec.id);
        let (path, driver) = launch_driver(d, &rec, &agent_dir, launch.n);
        let Some(reduced) = replay(&path, driver, launch.n, launch.last_seq)? else {
            unavailable.push(launch.n);
            continue;
        };
        if reduced.incomplete {
            unavailable.push(launch.n);
        }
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
        conversation_generation: current.generation,
        transcript: TranscriptResult {
            entries: selected.into_iter().map(|(_, e)| e).collect(),
            cursor,
        },
        before,
        unavailable_launches: unavailable,
    })
}

/// This is a directory of *registered* prior sessions, not a scan of Pi's
/// session directory (which can also contain unrelated native sessions).
/// Bound both the database page and stat calls, even if many files vanished.
pub(crate) fn prior_sessions(
    d: &Daemon,
    rec: &AgentRecord,
    request: PriorSessionsParams,
) -> Result<PriorSessions> {
    const PAGE: usize = 16;
    let initial = d.cfg.harness.new_session(&rec.id);
    let rows = d.reg.archives(&rec.id, request.before, PAGE + 1)?;
    let before = (rows.len() > PAGE).then(|| rows[PAGE - 1].generation);
    let mut paths = Vec::new();
    for row in rows.into_iter().take(PAGE) {
        let expected = crate::agent::conversation_session(initial.clone(), row.generation)?;
        if expected != row.session || expected == rec.session_ref {
            return Err("prior session identity does not match this director".into());
        }
        let SessionRef::Pi { session_file } = expected else {
            return Err("not a Pi session".into());
        };
        if available_session(&session_file) {
            paths.push(session_file);
        }
    }
    Ok(PriorSessions { paths, before })
}

/// Never follow substituted symlinks in the managed Pi session collection.
/// XDG itself can be a symlink. An unmaterialized Pi session is normal.
fn available_session(path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    let Some(collection) = dir.parent() else {
        return false;
    };
    path.is_absolute()
        && [collection, dir]
            .into_iter()
            .all(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
        && path.symlink_metadata().is_ok_and(|m| m.is_file())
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
        walk(&log, driver(), 1, Some(5), |cursor, _, step| {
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
        let reduced = replay(&log, driver(), 1, 5).unwrap().unwrap();
        assert!(!reduced.incomplete);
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
        let coverage = walk(&log, driver(), 1, None, |c, _, step| {
            events.push((c, matches!(step, Step::Hydrated(_))));
            true
        });
        assert_eq!(coverage.unwrap(), Coverage::Complete);
        let at = Cursor {
            launch: 1,
            seq: 2,
            idx: 0,
        };
        assert_eq!(events, [(at, true)]);
        let reduced = replay(&log, driver(), 1, 2).unwrap().unwrap();
        assert!(!reduced.incomplete);
        assert_eq!(reduced.cursor, Some(at));
        assert_eq!(reduced.transcript.entries().len(), 1);
    }

    #[test]
    fn skipped_journal_record_fences_proof_in_transcript_and_event_replay() {
        use std::sync::Arc;

        use demi_adapters::command::HarnessCommand;
        use demi_protocol::acp::{ContentBlock, SessionUpdate};
        use demi_protocol::meta::{DemiMeta, ProjectResultProvenance};

        fn text_row(update: &SessionUpdate) -> Option<(&str, Option<String>, bool)> {
            let (SessionUpdate::UserMessageChunk(chunk) | SessionUpdate::AgentMessageChunk(chunk)) =
                update
            else {
                return None;
            };
            let ContentBlock::Text(content) = &chunk.content else {
                return None;
            };
            Some((
                &content.text,
                chunk.message_id.as_ref().map(ToString::to_string),
                DemiMeta::read(chunk.meta.as_ref()).project_result.is_some(),
            ))
        }

        let temp = tempfile::tempdir().unwrap();
        let mut d = crate::daemon::test_support::daemon(temp.path());
        Arc::get_mut(&mut d).unwrap().cfg.harness =
            Arc::new(PiHarness::from_env(temp.path()).unwrap());
        let root = crate::daemon::test_support::director_record("root".into());
        d.reg.insert_agent(&root).unwrap();
        d.reg.insert_launch(&root.id, 1).unwrap();
        let dir = d.cfg.paths.agent_dir(&root.id);
        std::fs::create_dir_all(&dir).unwrap();
        let (log, mut driver) = launch_driver(&d, &root, &dir, 1);
        let body = "<agent-result>raw reply</agent-result>";
        let encoded = driver
            .encode(&HarnessCommand::DeliverProjectResult {
                text: body.into(),
                provenance: ProjectResultProvenance {
                    root_id: root.id.clone(),
                    lead_id: "lead".into(),
                },
            })
            .unwrap();
        let marker = |kind: &str, attempt: u32| {
            json!({"type":"extension_ui_request","method":"setStatus","statusKey":"demi.project_origin.v1",
                   "statusText":json!({"kind":kind,"epoch":"fixture-epoch","attempt":attempt}).to_string()})
        };
        let user = json!({"role":"user","timestamp":3,"content":[{"type":"text","text":body}]});
        let assistant = json!({"role":"assistant","content":[{"type":"text","text":"assistant"}]});
        let records = [
            (
                'o',
                json!({"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"prefix"}]}}),
            ),
            ('t', json!(null)),
            ('o', marker("ready", 0)),
            ('i', serde_json::from_str(&encoded.lines[0]).unwrap()),
            ('o', marker("prepared", 1)),
            (
                'o',
                json!({"type":"response","command":"prompt","id":encoded.response_ids[0],"success":true,
                        "data":{"disposition":"started"}}),
            ),
            ('o', marker("running", 1)),
            ('o', json!({"type":"agent_start"})),
            ('o', json!({"type":"turn_start"})),
            ('o', json!({"type":"message_start","message":user})),
            ('o', json!({"type":"message_end","message":user})),
            ('o', json!({"type":"message_start","message":assistant})),
            (
                'o',
                json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"assistant"}}),
            ),
            ('o', json!({"type":"message_end","message":assistant})),
            ('o', json!({"type":"agent_settled","aborted":false})),
        ];
        d.reg
            .set_last_seq(&root.id, 1, records.len() as u64)
            .unwrap();
        let mut intact_assistant = None;
        for (skip, tail) in [(false, false), (true, false), (false, true)] {
            let mut journal = String::new();
            for (i, (dir, body)) in records.iter().enumerate() {
                use std::fmt::Write as _;
                let seq = i + 1;
                if tail && seq == records.len() {
                    break;
                }
                if skip && seq == 2 {
                    // The line reader skips this bad envelope, retaining later rows.
                    writeln!(journal, "2\ttorn-record").unwrap();
                } else {
                    writeln!(journal, "{seq}\t{dir}\t{seq}\t{body}").unwrap();
                }
            }
            std::fs::write(&log, journal).unwrap();
            let page = page(&d, root.clone(), None, 20, None).unwrap();
            assert_eq!(!page.unavailable_launches.is_empty(), skip || tail);
            let rows: Vec<_> = page
                .transcript
                .entries
                .iter()
                .filter_map(|e| text_row(&e.update))
                .collect();
            let [prefix, raw, reply] = rows.as_slice() else {
                panic!("expected all displayable messages: {rows:?}");
            };
            assert_eq!([prefix.0, raw.0, reply.0], ["prefix", body, "assistant"]);
            assert_eq!(
                raw.2, !skip,
                "display proof survives only the intact prefix"
            );
            if skip {
                assert_ne!(
                    reply.1, intact_assistant,
                    "post-gap ID cannot match a live result"
                );
            } else if !tail {
                assert!(reply.1.is_some());
                intact_assistant.clone_from(&reply.1);
            }

            // Even when the subscriber's cursor is *after* the skipped record,
            // replay must fence proof before forwarding later chunks, then resync.
            let mut events = Vec::new();
            let complete = events_after(
                &d,
                &root,
                Cursor {
                    launch: 1,
                    seq: 3,
                    idx: 0,
                },
                |e| {
                    events.push(e);
                    true
                },
            )
            .unwrap();
            assert_eq!(complete, !skip && !tail);
            let streamed: Vec<_> = events
                .iter()
                .filter_map(|e| match &e.event {
                    AgentEvent::Update(update) => text_row(update),
                    _ => None,
                })
                .collect();
            assert_eq!(streamed.as_slice(), &rows[1..]);
        }
    }

    #[test]
    fn missing_prefix_is_incomplete_without_a_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let harness = PiHarness::from_env(dir.path()).unwrap();
        let driver = harness.driver(AgentId::from("a"), 1, dir.path().to_owned());
        let log = dir.path().join("events.1.log");
        std::fs::write(&log, "2\tt\t2\t\n").unwrap();
        assert_eq!(
            walk(&log, driver, 1, None, |_, _, _| true).unwrap(),
            Coverage::Incomplete
        );
    }

    #[test]
    fn walk_keeps_missing_and_io_error_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let harness = PiHarness::from_env(dir.path()).unwrap();
        let driver = || harness.driver(AgentId::from("a"), 1, dir.path().to_owned());

        let missing = dir.path().join("missing.log");
        assert_eq!(
            walk(&missing, driver(), 1, None, |_, _, _| true).unwrap(),
            Coverage::Missing
        );

        let invalid = std::path::Path::new("\0");
        let error = walk(invalid, driver(), 1, None, |_, _, _| true).unwrap_err();
        assert!(error.starts_with("history "), "{error}");

        let error = walk(dir.path(), driver(), 1, None, |_, _, _| true).unwrap_err();
        assert!(error.starts_with("history read: "), "{error}");
    }
}
