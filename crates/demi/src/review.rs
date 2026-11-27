//! Client-local external review driver. Only the tuicr v0.30 CLI contract is supported.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use demi_daemon::paths::{Paths, private_dir};
use demi_daemon::util::Result;
use demi_protocol::daemon::method;
use demi_protocol::ids::AgentId;
use demi_protocol::workspace::{ReviewTarget, ReviewTargetParams};
use demi_tui::{ActionJob, ActionOutput, ForegroundAction, ReviewAction, ReviewNotes};
use serde::Deserialize;

use crate::Client;

pub(crate) const VIEWER_ENTRY: &str = "__review-viewer";
const START_MARKER: &str = "tuicr-session: ";
const MAX_OUTPUT: usize = 512 * 1024;
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct ReviewSlot(Arc<Mutex<Option<Session>>>);

struct Session {
    lead: AgentId,
    target: ReviewTarget,
    viewer: Vec<String>,
    zmx: Vec<String>,
    namespace: PathBuf,
    name: String,
    marker: PathBuf,
    binding: Option<(String, PathBuf)>,
    existing_paths: HashSet<PathBuf>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Only the marker we created. Neither viewer state nor a zmx socket is ours to delete.
        let _ = fs::remove_file(&self.marker);
    }
}

impl Session {
    fn new(paths: &Paths, lead: AgentId, target: ReviewTarget) -> Result<Self> {
        let viewer = demi_daemon::config::external_review_command()?;
        let zmx = match std::env::var("DEMI_ZMX_COMMAND") {
            Ok(value) => serde_json::from_str::<Vec<String>>(&value)
                .map_err(|e| format!("DEMI_ZMX_COMMAND: {e}"))?,
            Err(std::env::VarError::NotPresent) => vec!["zmx".into()],
            Err(error) => return Err(format!("DEMI_ZMX_COMMAND: {error}")),
        };
        command(&zmx)?;
        // The CLI does not expose the full revision range of an existing saved
        // review. Do not adopt a pre-existing file on the strength of a short slug.
        let existing_paths = session_list(&viewer, &target.cwd)?
            .into_iter()
            .filter(|row| row.kind == "local")
            .map(|row| row.path)
            .collect();
        let namespace = paths.runtime.join("review-zmx");
        private_dir(&paths.runtime)?;
        private_dir(&namespace)?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let name = format!("r-{:x}-{nonce:x}", std::process::id());
        let marker = namespace.join(format!(".{name}.slug"));
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&marker)
            .map_err(|e| format!("reserve review marker: {e}"))?;
        Ok(Self {
            lead,
            target,
            viewer,
            zmx,
            namespace,
            name,
            marker,
            binding: None,
            existing_paths,
        })
    }

    fn zmx_command(&self) -> Result<Command> {
        let mut cmd = command(&self.zmx)?;
        cmd.env("ZMX_DIR", &self.namespace)
            .env_remove("ZMX_SESSION")
            .env_remove("ZMX_SESSION_PREFIX")
            .env_remove("ZMX_NO_DETACH_KEY");
        Ok(cmd)
    }

    fn is_live(&self) -> Result<bool> {
        let mut cmd = self.zmx_command()?;
        let listing = capture(cmd.args(["list", "--short"]), "list review sessions")?;
        Ok(listing.lines().any(|line| line.trim() == self.name))
    }

    fn foreground(&self, start: bool) -> Result<ForegroundAction> {
        let mut cmd = self.zmx_command()?;
        let exe = std::env::current_exe().map_err(|e| format!("locate Demi: {e}"))?;
        cmd.current_dir(&self.target.cwd)
            .args(["attach", &self.name])
            .arg(exe)
            .arg(VIEWER_ENTRY);
        if start {
            cmd.arg(&self.marker)
                .args(&self.viewer)
                .args(["--no-update-check", "-r"])
                .arg(format!(
                    "commit_id({})..commit_id({})",
                    self.target.base, self.target.tip
                ));
        }
        // If the session disappears after the liveness probe, the no-args helper
        // exits instead of opening a shell or starting another viewer.
        Ok(Box::new(move || {
            let status = cmd
                .status()
                .map_err(|e| format!("start review terminal: {e}"))?;
            if status.success() {
                Ok(())
            } else {
                Err(format!("review terminal exited with {status}"))
            }
        }))
    }

    fn bind(&mut self) -> Result<PathBuf> {
        let marker = fs::read_to_string(&self.marker)
            .map_err(|e| format!("read review startup marker: {e}"))?;
        let slug = marker.trim_end_matches('\n');
        if slug.is_empty() || slug.starts_with('-') || slug.chars().any(char::is_control) {
            return Err("Viewer did not announce a valid tuicr session; notes not imported".into());
        }
        let path = session_path(session_list(&self.viewer, &self.target.cwd)?, slug)?;
        if self.existing_paths.contains(&path) {
            return Err("Review file predated this launch; use tuicr's manual export".into());
        }
        if self
            .binding
            .as_ref()
            .is_some_and(|(old_slug, old_path)| old_slug != slug || old_path != &path)
        {
            return Err("Saved review identity changed; notes not imported".into());
        }
        self.binding = Some((slug.into(), path.clone()));
        Ok(path)
    }
}

struct Job {
    slot: Arc<Mutex<Option<Session>>>,
    paths: Paths,
    lead: AgentId,
    operation: ReviewAction,
}

impl ReviewSlot {
    pub(super) fn job(
        &self,
        paths: Paths,
        lead: AgentId,
        operation: ReviewAction,
    ) -> Box<dyn ActionJob> {
        Box::new(Job {
            slot: self.0.clone(),
            paths,
            lead,
            operation,
        })
    }
}

impl Job {
    fn verify(&self, tip: String) -> Result<ReviewTarget> {
        let mut client = Client::connect(&self.paths)?;
        client
            .request(
                method::WORKSPACES_REVIEW_TARGET,
                &ReviewTargetParams {
                    id: self.lead.clone(),
                    tip,
                },
                "verify external review target",
            )
            .map_err(String::from)
    }

    fn existing<'a>(&self, slot: &'a mut Option<Session>) -> Result<&'a mut Session> {
        let session = slot
            .as_mut()
            .filter(|session| session.lead == self.lead)
            .ok_or("No review for this lead; open one with space e and the full tip")?;
        if self.verify(session.target.tip.clone())? != session.target {
            return Err("The lead's registered workspace or review context changed".into());
        }
        Ok(session)
    }

    fn import(&self) -> Result<ActionOutput> {
        let mut slot = self.slot.lock().map_err(|_| "Review state unavailable")?;
        let session = self.existing(&mut slot)?;
        let path = session.bind()?;
        let mut cmd = command(&session.viewer)?;
        let json = capture(
            cmd.current_dir(&session.target.cwd)
                .args(["review", "comments", "--session"])
                .arg(path),
            "read saved review notes",
        )?;
        let notes = parse_notes(&json)?;
        Ok(ActionOutput::Review(ReviewNotes {
            lead: session.lead.clone(),
            base: session.target.base.clone(),
            tip: session.target.tip.clone(),
            notes,
        }))
    }
}

impl ActionJob for Job {
    fn background(&mut self) -> Option<Result<ActionOutput>> {
        matches!(self.operation, ReviewAction::Import).then(|| self.import())
    }

    fn prepare(&mut self) -> Result<ForegroundAction> {
        let ReviewAction::Open { tip } = &self.operation else {
            return Err("Expected external review launch".into());
        };
        let mut slot = self.slot.lock().map_err(|_| "Review state unavailable")?;
        if let Some(tip) = tip {
            if let Some(current) = &*slot
                && current.is_live()?
            {
                return Err("Another review viewer is live; resume it with empty Enter and quit it before opening a new one".into());
            }
            let target = self.verify(tip.clone())?;
            let session = Session::new(&self.paths, self.lead.clone(), target)?;
            let foreground = session.foreground(true)?;
            *slot = Some(session);
            return Ok(foreground);
        }
        let session = self.existing(&mut slot)?;
        if !session.is_live()? {
            return Err("Review viewer is closed; space E can still import its saved notes".into());
        }
        session.foreground(false)
    }

    fn finish(&mut self, result: Result<()>) -> Result<String> {
        let mut slot = self.slot.lock().map_err(|_| "Review state unavailable")?;
        let session = slot.as_mut().ok_or("Review state unavailable")?;
        let live = session.is_live();
        if let Err(error) = result {
            if matches!(self.operation, ReviewAction::Open { tip: None })
                && matches!(live, Ok(false))
            {
                return Err(format!(
                    "Review viewer is no longer available; space E can still read saved notes ({error})"
                ));
            }
            return Err(error);
        }
        let live = live?;
        let import = session.bind();
        let state = if live {
            "Review detached; space e, empty Enter resumes"
        } else {
            "Review viewer ended"
        };
        Ok(match import {
            Ok(_) => format!("{state}; space E imports saved notes"),
            Err(error) => format!("{state}; import unavailable: {error}"),
        })
    }
}

fn command(argv: &[String]) -> Result<Command> {
    let (program, args) = argv
        .split_first()
        .filter(|(p, _)| !p.trim().is_empty())
        .ok_or("Expected an executable argv prefix")?;
    let mut cmd = Command::new(program);
    cmd.args(args);
    Ok(cmd)
}

fn capture(cmd: &mut Command, description: &str) -> Result<String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{description}: {e}"))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take((MAX_OUTPUT + 1) as u64)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    let deadline = Instant::now() + QUERY_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            outcome => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match outcome {
                    Err(e) => format!("{description}: {e}"),
                    _ => format!("{description} timed out"),
                });
            }
        }
    };
    if !status.success() {
        return Err(format!("{description}: command exited with {status}"));
    }
    let bytes = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| format!("{description}: incomplete output"))?
        .map_err(|e| format!("{description}: {e}"))?;
    if bytes.len() > MAX_OUTPUT {
        return Err(format!("{description}: output exceeds review limit"));
    }
    String::from_utf8(bytes).map_err(|e| format!("{description}: {e}"))
}

#[derive(Deserialize)]
struct SessionEntry {
    slug: String,
    kind: String,
    path: PathBuf,
}

fn session_list(argv: &[String], cwd: &Path) -> Result<Vec<SessionEntry>> {
    let mut cmd = command(argv)?;
    let json = capture(
        cmd.current_dir(cwd)
            .args(["review", "list", "--repo"])
            .arg(cwd),
        "list saved reviews",
    )?;
    serde_json::from_str(&json).map_err(|e| format!("invalid tuicr session list: {e}"))
}

fn session_path(entries: Vec<SessionEntry>, slug: &str) -> Result<PathBuf> {
    let mut matching = entries
        .into_iter()
        .filter(|e| e.kind == "local" && e.slug == slug);
    let entry = matching
        .next()
        .filter(|entry| {
            entry.path.is_absolute() && entry.path.extension().is_some_and(|x| x == "json")
        })
        .ok_or("No exact saved session for the announced viewer")?;
    if matching.next().is_some() {
        return Err("Ambiguous saved tuicr session".into());
    }
    Ok(entry.path)
}

#[derive(Deserialize)]
struct Comment {
    id: String,
    path: Option<String>,
    start_line: Option<u32>,
    end_line: Option<u32>,
    side: Option<Side>,
    author: Option<String>,
    lifecycle_state: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Side {
    Old,
    New,
}

fn parse_notes(json: &str) -> Result<Vec<(String, String)>> {
    fn clean(text: &str) -> String {
        text.chars()
            .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
            .collect()
    }
    fn inline(text: &str) -> String {
        text.chars().flat_map(|ch| ch.escape_debug()).collect()
    }
    let comments: Vec<Comment> =
        serde_json::from_str(json).map_err(|e| format!("invalid tuicr comments JSON: {e}"))?;
    let mut ids = HashSet::new();
    comments
        .into_iter()
        .filter(|c| c.lifecycle_state == "local_draft")
        .map(|c| {
            if c.id.is_empty() || c.id.chars().any(char::is_control) || !ids.insert(c.id.clone()) {
                return Err("Missing or duplicate saved comment identity".into());
            }
            let path = c.path.as_deref().map(Path::new);
            if path.is_some_and(|p| {
                p.as_os_str().is_empty()
                    || p.components()
                        .any(|part| !matches!(part, Component::Normal(_)))
            }) {
                return Err("Invalid path in saved review note".into());
            }
            let location = match (c.path, c.start_line, c.end_line, c.side) {
                (Some(path), Some(start), Some(end), Some(side)) if start > 0 && end >= start => {
                    let side = match side {
                        Side::Old => "old",
                        Side::New => "new",
                    };
                    let line = if start == end {
                        start.to_string()
                    } else {
                        format!("{start}-{end}")
                    };
                    format!("{} ({side} {line})", inline(&path))
                }
                (Some(path), None, None, None) => format!("{} (file)", inline(&path)),
                (None, None, None, None) => "Whole review".into(),
                _ => return Err("Saved review note has an invalid line anchor".into()),
            };
            let author = c
                .author
                .map_or_else(String::new, |a| format!(" [tuicr author: {}]", inline(&a)));
            Ok((c.id, format!("{location}{author}\n{}", clean(&c.content))))
        })
        .collect()
}

/// Private entry in the review PTY. Never runs a shell or a Pi process.
/// Reads only the documented stderr machine marker; the tty is not scraped.
pub(crate) fn viewer_entry(args: &[String]) -> Result<()> {
    let (marker, viewer) = args.split_first().ok_or("Review viewer already ended")?;
    let mut marker = OpenOptions::new()
        .write(true)
        .open(marker)
        .map_err(|e| format!("open review marker: {e}"))?;
    let mut child = command(viewer)?
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("open external reviewer: {e}"))?;
    let stderr = child.stderr.take().expect("piped stderr");
    let mut wrote = false;
    for line in BufReader::new(stderr).lines() {
        let line = line.map_err(|e| format!("read viewer status: {e}"))?;
        if let Some(slug) = line.strip_prefix(START_MARKER)
            && !wrote
            && !slug.is_empty()
            && slug.len() < 4096
            && !slug.chars().any(char::is_control)
        {
            record_marker(&mut marker, slug)?;
            wrote = true;
        } else {
            eprintln!("{line}");
        }
    }
    let status = child
        .wait()
        .map_err(|e| format!("wait for external reviewer: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("external reviewer exited with {status}"))
    }
}

fn record_marker(file: &mut File, slug: &str) -> Result<()> {
    writeln!(file, "{slug}").map_err(|e| format!("record external review identity: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_only_one_exact_local_session() {
        let row =
            serde_json::json!({"slug": "repo/range", "kind": "local", "path": "/tmp/range.json"});
        let other =
            serde_json::json!({"slug": "repo/newer", "kind": "local", "path": "/tmp/newer.json"});
        let find = |list: serde_json::Value, slug: &str| {
            session_path(serde_json::from_value(list).unwrap(), slug)
        };
        let list = serde_json::json!([row, other]);
        assert_eq!(
            find(list.clone(), "repo/range").unwrap(),
            Path::new("/tmp/range.json")
        );
        assert!(find(list, "missing").is_err());
        assert!(find(serde_json::json!([row, row]), "repo/range").is_err());
    }

    #[test]
    fn preserves_old_new_file_and_review_anchors_and_rejects_bad_records() {
        let old = serde_json::json!({"id":"old", "path":"removed.rs", "start_line":2, "end_line":4,
            "side":"old", "author":"example", "content":"Restore the check", "lifecycle_state":"local_draft"});
        let new = serde_json::json!({"id":"new", "path":"renamed.rs", "start_line":7, "end_line":7,
            "side":"new", "content":"Use the existing helper", "lifecycle_state":"local_draft"});
        let file = serde_json::json!({"id":"file", "path":"binary", "content":"Drop binary", "lifecycle_state":"local_draft"});
        let summary = serde_json::json!({"id":"summary", "content":"Please simplify", "lifecycle_state":"local_draft"});
        let remote = serde_json::json!({"id":"remote", "content":"Not a local draft", "lifecycle_state":"submitted"});
        let notes =
            parse_notes(&serde_json::json!([old, new, file, summary, remote]).to_string()).unwrap();
        assert_eq!(
            notes
                .iter()
                .map(|(_, note)| note.as_str())
                .collect::<Vec<_>>(),
            [
                "removed.rs (old 2-4) [tuicr author: example]\nRestore the check",
                "renamed.rs (new 7)\nUse the existing helper",
                "binary (file)\nDrop binary",
                "Whole review\nPlease simplify",
            ]
        );
        assert!(parse_notes(&serde_json::json!([old, old]).to_string()).is_err());
        let mut bad = new;
        bad["end_line"] = serde_json::json!(0);
        assert!(parse_notes(&serde_json::json!([bad]).to_string()).is_err());
    }
}
