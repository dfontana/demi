//! Query-time replay only: no historical transcript cache or replay tasks.
//! One launch is reduced at a time, reading records incrementally. Only the
//! selected page survives between launches. Harness formats stay in Driver.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use demi_adapters::driver::{Driver, Output};
use demi_protocol::daemon::TranscriptResult;
use demi_protocol::event::{AgentEvent, TranscriptEntry};
use demi_protocol::history::{TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, Timestamp};
use demi_protocol::transcript::Transcript;

use crate::daemon::Daemon;
use crate::registry::AgentRecord;
use crate::shim::{self, Dir};
use crate::util::{Result, ctx};

pub(crate) const DEFAULT_LIMIT: usize = 200;

pub(crate) type Selected = Vec<(TranscriptPosition, TranscriptEntry)>;

/// A live actor's launch, served from its in-memory transcript (the same
/// reducer up to its processed seq), so its log is never decoded here.
#[derive(Debug)]
pub(crate) struct Live {
    pub launch: u32,
    pub cursor: Option<Cursor>,
    pub replaces_history: bool,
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
    /// A resetting Hydrated read replaces the entire earlier display
    /// history, exactly as the actor does; an incremental one appends.
    replaces_history: bool,
}

fn replay(path: &Path, mut driver: Box<dyn Driver>, n: u32) -> Result<Option<Reduced>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("history {}: {e}", path.display())),
    };
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut reduced = Reduced {
        transcript: Transcript::default(),
        cursor: None,
        replaces_history: false,
    };
    let mut last_seq = 0;
    let mut last_at = Timestamp(0);
    loop {
        buf.clear();
        if reader
            .read_until(b'\n', &mut buf)
            .map_err(ctx("history read"))?
            == 0
            || buf.pop() != Some(b'\n')
        {
            break;
        }
        let Some(r) = shim::parse_record(&buf) else {
            continue;
        };
        let events = match r.dir {
            Dir::Out => {
                let mut events = Vec::new();
                for output in driver.decode(&r.body, r.at) {
                    match output {
                        Output::Event(e) => events.push(e),
                        Output::Hydrated(Ok(h)) => {
                            if h.reset {
                                reduced.transcript = Transcript::default();
                                reduced.replaces_history = true;
                            }
                            for e in h.entries {
                                reduced.transcript.apply(e.at, &e.update);
                            }
                        }
                        Output::Hydrated(Err(_)) | Output::Probed => {}
                    }
                }
                events
            }
            Dir::In => driver.decode_input(&r.body, r.at),
            Dir::Tick => driver.expire(r.at),
        };
        for (idx, e) in events.into_iter().enumerate() {
            apply(
                &mut reduced,
                Cursor {
                    launch: n,
                    seq: r.seq,
                    idx: idx as u32,
                },
                r.at,
                e,
            );
        }
        last_seq = r.seq;
        last_at = r.at;
    }
    for e in driver.finish() {
        let idx = reduced
            .cursor
            .filter(|c| c.seq == last_seq)
            .map_or(0, |c| c.idx + 1);
        apply(
            &mut reduced,
            Cursor {
                launch: n,
                seq: last_seq,
                idx,
            },
            last_at,
            e,
        );
    }
    Ok(Some(reduced))
}

fn apply(reduced: &mut Reduced, cursor: Cursor, at: Timestamp, e: AgentEvent) {
    if let AgentEvent::Update(u) = e {
        reduced.transcript.apply(at, &u);
    }
    reduced.cursor = Some(cursor);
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
        done = selected.len() > limit || l.replaces_history;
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
        let path = d
            .cfg
            .paths
            .agent_dir(&rec.id)
            .join(format!("events.{}.log", launch.n));
        let driver = d
            .cfg
            .harness
            .driver(rec.id.clone(), launch.n, rec.cwd.clone());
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
        done = selected.len() > limit || reduced.replaces_history;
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
        format!("events.{n}.log"),
        format!("stderr.{n}.log"),
        format!("exit.{n}.json"),
        format!("launch.{n}.json"),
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
    Ok(shim::alive(&d.cfg.paths.agent_dir(id)) || d.reg.lease(id)?.is_some_and(|l| l.active()))
}
