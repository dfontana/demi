//! Launching and driving `pi --mode rpc` (REFERENCE › Pi RPC), and settling
//! session drift from the bridge's trace after an attach (DESIGN §8).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use demi_protocol::acp::{Notice, NoticeSeverity, SessionUpdate};
use demi_protocol::agent::{HarnessId, SessionRef};
use demi_protocol::attach::{SessionTraceRecord, TraceEvent};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::{AgentId, Timestamp};

use super::{Decoded, PiCodec, entry_tail, hydrate_entries, session_has_messages};
use crate::command::AgentCommand;
use crate::driver::{Drift, Driver, Harness, Idle, Launch, Output};

const BRIDGE: &str = include_str!("../../../../bridge/index.ts");

#[derive(Debug, Clone)]
pub struct PiHarness {
    /// The Pi command; Demi appends `--mode rpc --session …`.
    pub command: Vec<String>,
    /// An explicit bridge file; otherwise the embedded one is installed.
    pub bridge: Option<PathBuf>,
    /// Where the embedded bridge is installed.
    pub state: PathBuf,
    /// Holds `pi-sessions/<agent>/`.
    pub data: PathBuf,
}

impl PiHarness {
    /// `DEMI_PI_COMMAND` (a JSON string array) overrides `pi`;
    /// `DEMI_BRIDGE_PATH` names an explicit bridge file.
    pub fn from_env(state: &Path, data: &Path) -> Result<Self, String> {
        let command = match std::env::var("DEMI_PI_COMMAND") {
            Ok(s) => serde_json::from_str(&s).map_err(|e| format!("DEMI_PI_COMMAND: {e}"))?,
            Err(_) => vec!["pi".into()],
        };
        Ok(PiHarness {
            command,
            bridge: std::env::var_os("DEMI_BRIDGE_PATH").map(PathBuf::from),
            state: state.to_owned(),
            data: data.to_owned(),
        })
    }

    fn bridge(&self) -> Result<PathBuf, String> {
        if let Some(p) = &self.bridge {
            if !p.is_file() || !p.is_absolute() {
                return Err("DEMI_BRIDGE_PATH must name an absolute extension file".into());
            }
            return Ok(p.clone());
        }
        // Bundle the tiny hook in the binary. No source-tree or ~/.pi dependency.
        let dir = self.state.join("bridge-v1");
        std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir: {e}"))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod: {e}"))?;
        let path = dir.join("index.ts");
        if std::fs::read_to_string(&path).ok().as_deref() != Some(BRIDGE) {
            let tmp = dir.join(format!("{}.{}.tmp", std::process::id(), unique()));
            std::fs::write(&tmp, BRIDGE).map_err(|e| format!("bundle bridge: {e}"))?;
            std::fs::rename(tmp, &path).map_err(|e| format!("install bridge: {e}"))?;
        }
        Ok(path)
    }
}

fn unique() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

impl Harness for PiHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Pi
    }

    fn new_session(&self, agent: &AgentId) -> SessionRef {
        SessionRef::Pi {
            session_file: self.session_dir(agent).join(format!("{agent}.jsonl")),
        }
    }

    /// Pi's `--session-dir` for one agent; never deleted automatically.
    fn session_dir(&self, agent: &AgentId) -> PathBuf {
        self.data.join("pi-sessions").join(&agent.0)
    }

    /// The same flags for every Pi launch Demi makes, headless or attached.
    fn argv(&self, l: &Launch) -> Result<Vec<String>, String> {
        let SessionRef::Pi { session_file } = l.session else {
            return Err("not a Pi session".into());
        };
        let dir = session_file.parent().ok_or("bad session path")?;
        std::fs::create_dir_all(dir).map_err(|e| format!("pi session dir: {e}"))?;
        let mut argv = self.command.clone();
        if l.headless {
            argv.extend(["--mode".into(), "rpc".into()]);
        }
        argv.extend([
            "--session".into(),
            session_file.to_string_lossy().into_owned(),
            "--session-dir".into(),
            self.session_dir(l.agent).to_string_lossy().into_owned(),
            "--extension".into(),
            self.bridge()?.to_string_lossy().into_owned(),
        ]);
        if let Some(m) = l.model {
            argv.extend(["--model".into(), m.into()]);
        }
        if let Some(t) = l.thinking {
            argv.extend(["--thinking".into(), t.into()]);
        }
        Ok(argv)
    }

    fn driver(&self, agent: AgentId, launch: u32, cwd: PathBuf) -> Box<dyn Driver> {
        Box::new(PiDriver {
            codec: PiCodec::new(agent.clone(), launch, agent.0.clone(), cwd.clone()),
            agent,
            cwd,
            hydrating: None,
        })
    }

    fn settle(&self, d: &Drift) -> (SessionRef, Option<String>) {
        settle(d)
    }

    fn entry_tail(&self, session: &SessionRef) -> Option<String> {
        let SessionRef::Pi { session_file } = session else {
            return None;
        };
        entry_tail(&std::fs::read(session_file).ok()?)
    }
}

pub struct PiDriver {
    codec: PiCodec,
    agent: AgentId,
    cwd: PathBuf,
    /// The `since` of the logged `get_entries` awaiting its answer.
    hydrating: Option<Option<String>>,
}

impl Driver for PiDriver {
    fn encode(&mut self, cmd: &AgentCommand) -> Result<Vec<String>, String> {
        self.codec.encode(cmd).map_err(|e| e.to_string())
    }

    fn decode(&mut self, line: &[u8], at: Timestamp) -> Vec<Output> {
        let mut out = Vec::new();
        for d in self.codec.decode(line, at) {
            match d {
                Decoded::Event(e) => out.push(Output::Event(e)),
                Decoded::Response(r) if r.command == "get_state" => out.push(Output::Probed),
                Decoded::Response(r) if r.command == "get_entries" => {
                    let Some(since) = self.hydrating.take() else {
                        continue;
                    };
                    out.push(Output::Hydrated(if r.success {
                        hydrate_entries(
                            self.agent.clone(),
                            &self.cwd,
                            &r.data,
                            since.as_deref(),
                            at,
                        )
                    } else {
                        Err(r.error.unwrap_or_else(|| "get_entries refused".into()))
                    }));
                }
                Decoded::Response(r) if r.command == "clear_queue" => {
                    // Pi answers `{steering:[…], followUp:[…]}`; steers were due first.
                    let texts = ["steering", "followUp"]
                        .iter()
                        .flat_map(|k| r.data[*k].as_array().cloned().unwrap_or_default())
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect();
                    out.push(Output::QueueCleared(texts));
                }
                Decoded::Response(_) => {}
            }
        }
        out
    }

    fn decode_oversized(&mut self, head: &[u8], bytes: u64, at: Timestamp) -> Vec<Output> {
        // A whole session can outgrow the cap: fail the hydration with its
        // real reason, once, instead of the generic warning.
        if self.hydrating.is_some() && contains(head, br#""command":"get_entries""#) {
            self.hydrating = None;
            let mut out: Vec<Output> = self
                .codec
                .expire(at)
                .into_iter()
                .map(Output::Event)
                .collect();
            let reason = format!(
                "response {:.1} MB exceeds the 8 MiB record cap",
                bytes as f64 / 1e6
            );
            let notice = Notice::new(
                NoticeSeverity::Warning,
                "couldn't load Pi's session after attach",
            )
            .description(Some(format!(
                "{reason}; the agent continues, see Pi's session file"
            )));
            out.push(Output::Event(AgentEvent::Update(SessionUpdate::Notice(
                notice,
            ))));
            out.push(Output::Hydrated(Err(format!(
                "couldn't load Pi's session after attach: {reason}"
            ))));
            return out;
        }
        self.codec
            .decode_oversized(head, bytes, at)
            .into_iter()
            .filter_map(|d| match d {
                Decoded::Event(e) => Some(Output::Event(e)),
                Decoded::Response(_) => None,
            })
            .collect()
    }

    fn decode_input(&mut self, line: &[u8], at: Timestamp) -> Vec<AgentEvent> {
        if let Ok(r) = serde_json::from_slice::<serde_json::Value>(line)
            && r["type"] == "get_entries"
        {
            self.hydrating = Some(r["since"].as_str().map(str::to_owned));
        }
        self.codec.decode_input(line, at)
    }

    fn expire(&mut self, now: Timestamp) -> Vec<AgentEvent> {
        self.codec.expire(now)
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        self.codec.next_deadline()
    }

    fn finish(&mut self) -> Vec<AgentEvent> {
        self.codec.finish()
    }

    fn is_busy(&self) -> bool {
        self.codec.is_busy()
    }

    fn has_open_requests(&self) -> bool {
        self.codec.open_dialogs().next().is_some()
    }

    /// Pi handles RPC commands concurrently: `get_state` can read idle during
    /// prompt input or auth preflight. Idle is confirmed only by a sample
    /// requested after every prompt's own receipt.
    fn idle(&self) -> Idle {
        if self.codec.idle_confirmed() && !self.codec.is_busy() {
            Idle::Confirmed
        } else if self.codec.awaiting_receipts() {
            Idle::AwaitingReceipts
        } else {
            Idle::Unconfirmed
        }
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Trace includes switches outside Demi's session dir. Skip unsaved /new starts
/// in favor of the last saved start, not necessarily the original reference.
/// Malformed/torn tail is ignored.
fn settle(d: &Drift) -> (SessionRef, Option<String>) {
    let trace = std::fs::read_to_string(d.trace).unwrap_or_default();
    let mut skipped_unsaved = false;
    for r in trace
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<SessionTraceRecord>(l).ok())
        .filter(|r| r.event == TraceEvent::SessionStart)
    {
        let Some(path) = r.session_file.filter(|p| p.is_absolute() && p.is_file()) else {
            skipped_unsaved = true;
            continue;
        };
        let s = SessionRef::Pi { session_file: path };
        let mut note =
            (s != *d.original).then(|| format!("session changed while attached: {}", r.reason));
        if skipped_unsaved {
            let warning = "latest attached session was not saved; keeping last saved session";
            note = Some(match note {
                Some(n) => format!("{n}; {warning}"),
                None => warning.into(),
            });
        }
        return (s, note);
    }
    if skipped_unsaved {
        return (
            d.original.clone(),
            Some("attached session was not saved; keeping previous session".into()),
        );
    }
    // Missing trace: bounded fallback inside the original agent's session dir.
    let newest = std::fs::read_dir(d.session_dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                return None;
            }
            let modified = e
                .metadata()
                .ok()?
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_millis();
            if modified < u128::from(d.since.0) {
                return None;
            }
            let bytes = std::fs::read(&p).ok()?;
            session_has_messages(&bytes).then_some((modified, p))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    if let Some((_, p)) = newest {
        return (
            SessionRef::Pi { session_file: p },
            Some(
                "no session trace; selected newest saved session (outside-dir drift unknown)"
                    .into(),
            ),
        );
    }
    (
        d.original.clone(),
        Some("no session trace; keeping previous session (drift may be unknown)".into()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::SendMode;

    fn harness(dir: &Path) -> PiHarness {
        let bridge = dir.join("bridge.ts");
        PiHarness {
            command: vec!["pi".into()],
            bridge: Some(bridge),
            state: dir.join("state"),
            data: dir.join("data"),
        }
    }

    #[test]
    fn argv_keeps_the_session_inside_the_agents_dir() {
        let dir = std::env::temp_dir().join(format!("demi-pi-argv-{}", unique()));
        let h = harness(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(h.bridge.as_ref().unwrap(), "").unwrap();
        let agent = AgentId::from("a");
        let session = h.new_session(&agent);
        let launch = |headless| Launch {
            agent: &agent,
            session: &session,
            model: Some("m"),
            thinking: None,
            headless,
        };
        let argv = h.argv(&launch(true)).unwrap();
        let sessions = dir.join("data/pi-sessions/a");
        assert_eq!(argv[..3], ["pi", "--mode", "rpc"]);
        assert!(argv.contains(&sessions.join("a.jsonl").to_string_lossy().into_owned()));
        assert!(argv.ends_with(&["--model".into(), "m".into()]));
        assert!(sessions.is_dir());
        assert!(!h.argv(&launch(false)).unwrap().contains(&"rpc".into()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hydration_since_comes_from_the_logged_request() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let input = d
            .encode(&AgentCommand::Hydrate {
                since: Some("leaf".into()),
            })
            .unwrap()
            .remove(0);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&input).unwrap(),
            serde_json::json!({"id":"d1","type":"get_entries","since":"leaf"})
        );
        let reply = serde_json::json!({"type":"response","command":"get_entries","id":"d1","success":true,
            "data":{"entries":[{"type":"message","id":"new","parentId":"leaf","message":{"role":"user","content":"attached"}}],"leafId":"new"}}).to_string();
        // Unrequested answers are ignored; the logged request arms one.
        assert!(d.decode(reply.as_bytes(), Timestamp(2)).is_empty());
        d.decode_input(input.as_bytes(), Timestamp(1));
        let out = d.decode(reply.as_bytes(), Timestamp(2));
        assert!(matches!(&out[..], [Output::Hydrated(Ok(h))] if !h.reset && h.entries.len() == 1));
        assert!(d.decode(reply.as_bytes(), Timestamp(2)).is_empty());
    }

    #[test]
    fn an_oversized_get_entries_answer_fails_the_hydration() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        // Pi's own field order.
        let head =
            br#"{"id":"d1","type":"response","command":"get_entries","success":true,"data":{"#;
        let is_notice = |o: &Output, title: &str| matches!(o, Output::Event(AgentEvent::Update(SessionUpdate::Notice(n))) if n.title == title);
        // Unrequested: just the generic warning.
        let out = d.decode_oversized(head, 9_400_000, Timestamp(2));
        assert!(
            matches!(&out[..], [o] if is_notice(o, "dropped an oversized Pi record")),
            "{out:?}"
        );
        let input = d
            .encode(&AgentCommand::Hydrate { since: None })
            .unwrap()
            .remove(0);
        d.decode_input(input.as_bytes(), Timestamp(1));
        let out = d.decode_oversized(head, 9_400_000, Timestamp(2));
        let [notice, Output::Hydrated(Err(e))] = &out[..] else {
            panic!("{out:?}");
        };
        assert!(
            is_notice(notice, "couldn't load Pi's session after attach"),
            "{notice:?}"
        );
        assert_eq!(
            e,
            "couldn't load Pi's session after attach: response 9.4 MB exceeds the 8 MiB record cap"
        );
        // A huge agent_end is silent.
        let end = br#"{"type":"agent_end","messages":[{"role":"user""#;
        assert!(d.decode_oversized(end, 9 << 20, Timestamp(3)).is_empty());
    }

    #[test]
    fn responses_become_probe_and_hydration_outputs() {
        let h = harness(Path::new("/nonexistent"));
        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        assert_eq!(d.idle(), Idle::Unconfirmed);
        let send = AgentCommand::Send {
            text: "hi".into(),
            mode: SendMode::Auto,
        };
        for line in d.encode(&send).unwrap() {
            d.decode_input(line.as_bytes(), Timestamp(1));
        }
        assert_eq!(d.idle(), Idle::AwaitingReceipts);
        assert!(d.is_busy());

        let mut d = h.driver(AgentId::from("a"), 1, PathBuf::from("/repo"));
        let probe = d.encode(&AgentCommand::GetState).unwrap().remove(0);
        d.decode_input(probe.as_bytes(), Timestamp(1));
        let reply = r#"{"type":"response","id":"d1","command":"get_state","success":true,"data":{"isStreaming":false}}"#;
        assert_eq!(d.decode(reply.as_bytes(), Timestamp(2)), [Output::Probed]);
        assert_eq!(d.idle(), Idle::Confirmed);

        let cleared = r#"{"type":"response","id":"d9","command":"clear_queue","success":true,"data":{"steering":["s1"],"followUp":["f1","f2"]}}"#;
        assert_eq!(
            d.decode(cleared.as_bytes(), Timestamp(2)),
            [Output::QueueCleared(vec![
                "s1".into(),
                "f1".into(),
                "f2".into()
            ])]
        );

        let request = d.encode(&AgentCommand::Hydrate { since: None }).unwrap();
        d.decode_input(request[0].as_bytes(), Timestamp(2));
        let refused = r#"{"type":"response","id":"d2","command":"get_entries","success":false,"error":"Entry not found: x"}"#;
        assert_eq!(
            d.decode(refused.as_bytes(), Timestamp(3)).last(),
            Some(&Output::Hydrated(Err("Entry not found: x".into())))
        );
    }
}
