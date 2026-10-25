//! zmx handoff primitives. All subprocess waits are asynchronous, bounded,
//! and never run with the caller's ZMX_SESSION. See ATTACH.md for the host API.
use crate::{
    daemon::Config,
    registry::AgentRecord,
    util::{Result, ctx, now, ulid},
};
use demi_adapters::driver::{Drift, Launch};
use demi_protocol::{
    agent::SessionRef,
    attach::{AttachResult, AttachStatus, LeaseState},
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
    /// The original session's last saved entry before the TUI started;
    /// hydration reads only what follows it.
    #[serde(default)]
    pub since: Option<String>,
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
            session_dir: cfg.harness.session_dir(&rec.id),
            force,
            since: None,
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

/// The harness argv for `rec`, headless or for the interactive TUI.
pub(crate) fn argv(cfg: &Config, rec: &AgentRecord, headless: bool) -> Result<Vec<String>> {
    cfg.harness.argv(&Launch {
        agent: &rec.id,
        session: &rec.session_ref,
        model: rec.model.as_deref(),
        thinking: rec.spec.thinking.as_deref(),
        headless,
    })
}

/// Demi's identity env for EVERY harness launch, including hydration.
pub(crate) fn env(cfg: &Config, rec: &AgentRecord, headless: bool) -> BTreeMap<String, String> {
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
    env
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
    let argv = argv(cfg, rec, false)?;
    let mut env = env(cfg, rec, false);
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

/// The session to continue on after the interactive harness exited.
pub(crate) fn settle(cfg: &Config, lease: &Lease) -> (SessionRef, Option<String>) {
    cfg.harness.settle(&Drift {
        trace: &lease.trace,
        original: &lease.original,
        session_dir: &lease.session_dir,
        since: lease.status.started_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shell_quoting_is_literal() {
        assert_eq!(quote("a'b $x"), "'a'\\''b $x'");
    }
}
