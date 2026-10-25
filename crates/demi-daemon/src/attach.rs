//! zmx handoff primitives. All subprocess waits are asynchronous, bounded,
//! and never run with the caller's ZMX_SESSION. See ATTACH.md for the host API.
use crate::{
    daemon::Config,
    registry::AgentRecord,
    util::{Result, ctx, now, ulid},
};
use demi_protocol::{
    agent::SessionRef,
    attach::{AttachResult, AttachStatus, LeaseState, SessionTraceRecord, TraceEvent},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Lease {
    pub status: AttachStatus,
    pub original: SessionRef,
    pub trace: PathBuf,
    pub exit: PathBuf,
    pub session_dir: PathBuf,
    pub force: bool,
}
impl Lease {
    pub fn new(cfg: &Config, rec: &AgentRecord, force: bool) -> Self {
        let token = ulid();
        let dir = cfg.paths.agent_dir(&rec.id);
        Self {
            status: AttachStatus {
                lease_id: token.clone(),
                state: LeaseState::Releasing,
                zmx_session: format!("demi-{}-{token}", rec.id),
                started_at: now(),
                notice: None,
            },
            original: rec.session_ref.clone(),
            trace: dir.join(format!("session-trace.{token}.jsonl")),
            exit: dir.join(format!("attach.{token}.exit")),
            session_dir: cfg.paths.pi_sessions(&rec.id),
            force,
        }
    }
    pub fn active(&self) -> bool {
        matches!(
            self.status.state,
            LeaseState::Releasing | LeaseState::Attached | LeaseState::Resuming
        )
    }
    pub fn result(&self, cfg: &Config, rec: &AgentRecord) -> AttachResult {
        let mut argv = cfg.zmx.clone();
        argv.extend(["attach".into(), self.status.zmx_session.clone()]);
        AttachResult {
            lease_id: self.status.lease_id.clone(),
            argv,
            cwd: rec.cwd.clone(),
            env: BTreeMap::from([(
                "ZMX_DIR".into(),
                cfg.paths.runtime.join("zmx").to_string_lossy().into_owned(),
            )]),
            unset_env: vec!["ZMX_SESSION".into()],
            zmx_session: self.status.zmx_session.clone(),
        }
    }
}

pub(crate) fn bridge(cfg: &Config) -> Result<PathBuf> {
    if let Some(p) = &cfg.bridge {
        if !p.is_file() || !p.is_absolute() {
            return Err("DEMI_BRIDGE_PATH must name an absolute extension file".into());
        }
        return Ok(p.clone());
    }
    // Bundle the tiny hook in the binary. No source-tree or ~/.pi dependency.
    let dir = cfg.paths.state.join("bridge-v1");
    crate::daemon::private_dirs(&dir)?;
    let path = dir.join("index.ts");
    if std::fs::read_to_string(&path).ok().as_deref()
        != Some(include_str!("../../../bridge/index.ts"))
    {
        let tmp = dir.join(format!("{}.tmp", ulid()));
        std::fs::write(&tmp, include_str!("../../../bridge/index.ts"))
            .map_err(ctx("bundle bridge"))?;
        std::fs::rename(tmp, &path).map_err(ctx("install bridge"))?;
    }
    Ok(path)
}

/// Shared flags and identity for EVERY Pi launch, including hydration.
pub(crate) fn pi_plan(
    cfg: &Config,
    rec: &AgentRecord,
    headless: bool,
) -> Result<(Vec<String>, BTreeMap<String, String>)> {
    let SessionRef::Pi { session_file } = &rec.session_ref else {
        return Err("attach supports Pi only".into());
    };
    let mut argv = cfg.pi.clone();
    if headless {
        argv.extend(["--mode".into(), "rpc".into()]);
    }
    argv.extend([
        "--session".into(),
        session_file.to_string_lossy().into_owned(),
        "--session-dir".into(),
        cfg.paths
            .pi_sessions(&rec.id)
            .to_string_lossy()
            .into_owned(),
        "--extension".into(),
        bridge(cfg)?.to_string_lossy().into_owned(),
    ]);
    if let Some(m) = &rec.model {
        argv.extend(["--model".into(), m.clone()]);
    }
    if let Some(t) = &rec.spec.thinking {
        argv.extend(["--thinking".into(), t.clone()]);
    }
    let mut env = rec.spec.env.clone();
    // Identity wins over user extras. Clear inherited headless/trace values in launchers.
    env.insert("DEMI_AGENT_ID".into(), rec.id.0.clone());
    env.insert("DEMI_DEPTH".into(), rec.depth.to_string());
    env.insert(
        "DEMI_SOCKET".into(),
        cfg.paths.socket().to_string_lossy().into_owned(),
    );
    env.insert(
        "DEMI_RUNTIME_DIR".into(),
        cfg.paths.runtime.to_string_lossy().into_owned(),
    );
    env.remove("DEMI_HEADLESS");
    env.remove("DEMI_SESSION_TRACE");
    env.remove("DEMI_PARENT_ID");
    // The shim inherits the daemon env. Empty values prevent parent markers leaking.
    env.insert("DEMI_SESSION_TRACE".into(), String::new());
    env.insert("DEMI_SESSION_TRACE_OWNER".into(), String::new());
    env.insert(
        "DEMI_PARENT_ID".into(),
        rec.parent_id
            .as_ref()
            .map(|p| p.0.clone())
            .unwrap_or_default(),
    );
    env.insert(
        "DEMI_HEADLESS".into(),
        if headless { "1" } else { "" }.into(),
    );
    Ok((argv, env))
}

fn zmx(cfg: &Config) -> Result<Command> {
    let (bin, args) = cfg.zmx.split_first().ok_or("empty zmx command")?;
    let mut c = Command::new(bin);
    c.args(args)
        .env_remove("ZMX_SESSION")
        .env("ZMX_DIR", cfg.paths.runtime.join("zmx"))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    Ok(c)
}

pub(crate) async fn exists(cfg: &Config, name: &str) -> Result<bool> {
    let out = tokio::time::timeout(Duration::from_secs(5), zmx(cfg)?.arg("list").output())
        .await
        .map_err(|_| "zmx list timed out".to_string())?
        .map_err(ctx("zmx list"))?;
    if !out.status.success() {
        return Err(format!(
            "zmx list: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    // Match the whole name= token, never an id prefix or command substring.
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.split_whitespace().any(|t| t == format!("name={name}"))))
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub(crate) async fn create(cfg: &Config, rec: &AgentRecord, lease: &Lease) -> Result<()> {
    demi_shim::private_dir(&cfg.paths.runtime.join("zmx"))?;
    let (argv, mut env) = pi_plan(cfg, rec, false)?;
    env.insert(
        "DEMI_SESSION_TRACE".into(),
        lease.trace.to_string_lossy().into_owned(),
    );
    let gate = crate::writer::dir(cfg, &rec.id);
    let shell = format!(
        "old_umask=$(umask); umask 077; mkdir {gate} || exit 125; printf '%s' {owner} > {owner_file}; \
         umask \"$old_umask\"; {command} <&0 & child=$!; umask 077; printf '%s\\n%s\\n' \"$$\" \"$child\" > {pids}; \
         wait \"$child\"; rc=$?; rm -f {owner_file} {pids}; rmdir {gate}; \
         printf '%s\\n' \"$rc\" > {tmp}; mv {tmp} {exit}; exit \"$rc\"",
        gate = quote(&gate.to_string_lossy()),
        owner = quote(&format!("attach-{}", lease.status.lease_id)),
        owner_file = quote(&gate.join("owner").to_string_lossy()),
        pids = quote(&gate.join("pids").to_string_lossy()),
        command = argv.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" "),
        tmp = quote(&format!("{}.tmp", lease.exit.display())),
        exit = quote(&lease.exit.to_string_lossy()),
    );
    let mut c = zmx(cfg)?;
    c.current_dir(&rec.cwd)
        .envs(env)
        .env_remove("DEMI_HEADLESS")
        .arg("attach")
        .arg("--labels")
        .arg(format!("demi_agent={}", rec.id))
        .arg(&lease.status.zmx_session)
        .args(["sh", "-c", &shell]);
    let out = tokio::time::timeout(Duration::from_secs(10), c.output())
        .await
        .map_err(|_| "zmx create timed out (lease retained until reconciled)".to_string())?
        .map_err(ctx("zmx create"))?;
    if !out.status.success() {
        return Err(format!(
            "zmx create: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// Trace includes switches outside Demi's session dir. Skip unsaved /new starts
/// in favor of the last saved start, not necessarily the original reference.
/// Malformed/torn tail is ignored.
pub(crate) fn settle(lease: &Lease) -> (SessionRef, Option<String>) {
    let trace = std::fs::read_to_string(&lease.trace).unwrap_or_default();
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
            (s != lease.original).then(|| format!("session changed while attached: {}", r.reason));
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
            lease.original.clone(),
            Some("attached session was not saved; keeping previous session".into()),
        );
    }
    // Missing trace: bounded fallback inside the original agent's session dir.
    // Pi message shapes stay in the adapter, filesystem selection stays here.
    {
        let newest = std::fs::read_dir(&lease.session_dir)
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
                if modified < u128::from(lease.status.started_at.0) {
                    return None;
                }
                let bytes = std::fs::read(&p).ok()?;
                demi_adapters::pi::session_has_messages(&bytes).then_some((modified, p))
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
    }
    (
        lease.original.clone(),
        Some("no session trace; keeping previous session (drift may be unknown)".into()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shell_quoting_is_literal() {
        assert_eq!(quote("a'b $x"), "'a'\\''b $x'");
    }
}
