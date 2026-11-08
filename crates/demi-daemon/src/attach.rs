//! zmx handoff primitives. All subprocess waits are asynchronous, bounded,
//! and never run with the caller's ZMX_SESSION. See ATTACH.md for the host API.
use crate::{
    daemon::Config,
    registry::AgentRecord,
    util::{Result, ctx, now, ulid},
};
use demi_adapters::driver::Launch;
use demi_protocol::agent::McpSel;
use demi_protocol::attach::{
    ATTACH_EXEC_EXIT_FLAG, ATTACH_EXEC_LOCK_FLAG, ATTACH_EXEC_SEPARATOR, AttachResult,
    AttachStatus, LeaseState,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::process::Command;

const ZMX_LIST_TIMEOUT: Duration = Duration::from_secs(5);
const ZMX_CREATE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Lease {
    pub status: AttachStatus,
    pub exit: PathBuf,
    pub force: bool,
    /// The session's last saved entry before the TUI started; hydration
    /// reads only what follows it.
    #[serde(default)]
    pub since: Option<String>,
}
impl Lease {
    pub fn new(cfg: &Config, rec: &AgentRecord, force: bool) -> Result<Self> {
        let token = ulid()?;
        let dir = cfg.paths.agent_dir(&rec.id);
        Ok(Self {
            status: AttachStatus {
                lease_id: token.clone(),
                state: LeaseState::Releasing,
                zmx_session: format!("demi-{}-{token}", rec.id),
                started_at: now(),
                notice: None,
            },
            exit: dir.join(format!("attach.{token}.exit")),
            force,
            since: None,
        })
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
                cfg.paths.zmx_dir().to_string_lossy().into_owned(),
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
        tools: rec.spec.tools.as_deref(),
        // Director only, read from config at each launch; never persisted on
        // the spec, so its children never inherit it.
        exclude_tools: if rec.role == demi_protocol::agent::Role::Director {
            &cfg.director.exclude_tools
        } else {
            &[]
        },
        mcp: rec.spec.mcp.as_ref(),
        headless,
    })
}

/// Demi's identity env for EVERY harness launch, including hydration.
/// `places` (see `cache::places`) supplies `DEMI_CACHE_DIR` and the
/// expansions of `[launch] env`, which win over the dispatch environment but
/// never over Demi's own variables.
pub(crate) fn env(
    cfg: &Config,
    rec: &AgentRecord,
    headless: bool,
    places: &crate::config::Places,
) -> BTreeMap<String, String> {
    let mut env = rec.spec.env.clone();
    env.extend(cfg.launch_env.resolve(places));
    // Unset when there is none: the shim and zmx remove an inherited value.
    env.remove(CACHE_ENV);
    if let Some(cache) = &places.cache {
        env.insert(CACHE_ENV.into(), cache.to_string_lossy().into_owned());
    }
    // A provider snapshot is captured by the bridge at dispatch and persisted
    // in this agent's spec. Never inherit a stale value from demid's startup
    // environment when dispatch had no Pi parent snapshot.
    const MCP_SNAPSHOT_ENV: &str = "PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT";
    if !matches!(rec.spec.mcp.as_ref(), Some(McpSel::Inherit)) {
        env.remove(MCP_SNAPSHOT_ENV);
    }
    let snapshot = env.get(MCP_SNAPSHOT_ENV).cloned().unwrap_or_default();
    env.insert(MCP_SNAPSHOT_ENV.into(), snapshot);
    // Keep Pi's own resource directory consistent with the MCP catalog Demi
    // resolved, even when the configured override was relative to the daemon.
    env.insert(
        "PI_CODING_AGENT_DIR".into(),
        cfg.pi_agent_dir.to_string_lossy().into_owned(),
    );
    // Identity wins over user extras. Clear inherited headless values in launchers.
    env.insert("DEMI_AGENT_ID".into(), rec.id.0.clone());
    env.insert("DEMI_ROLE".into(), rec.role.as_str().into());
    env.insert("DEMI_DEPTH".into(), rec.depth.to_string());
    env.insert(
        "DEMI_SOCKET".into(),
        cfg.paths.socket().to_string_lossy().into_owned(),
    );
    env.insert(
        "DEMI_RUNTIME_DIR".into(),
        cfg.paths.runtime.to_string_lossy().into_owned(),
    );
    // The shim inherits the daemon env. Empty values prevent parent markers leaking.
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

/// Variables a launch removes from the environment it inherits from demid:
/// `DEMI_CACHE_DIR` and every `[launch] env`/repo template skipped for want
/// of a place, unless `env` (dispatch's own value) sets them.
pub(crate) fn unset(
    cfg: &Config,
    places: &crate::config::Places,
    env: &BTreeMap<String, String>,
) -> Vec<String> {
    std::iter::once(CACHE_ENV.to_owned())
        .chain(cfg.launch_env.skipped(places))
        .filter(|name| !env.contains_key(name))
        .collect()
}

fn zmx(cfg: &Config) -> Result<Command> {
    let (bin, args) = cfg.zmx.split_first().ok_or("empty zmx command")?;
    let mut c = Command::new(bin);
    c.args(args)
        .env_remove("ZMX_SESSION")
        .env("ZMX_DIR", cfg.paths.zmx_dir())
        .stdin(Stdio::null())
        .kill_on_drop(true);
    Ok(c)
}

pub(crate) async fn exists(cfg: &Config, name: &str) -> Result<bool> {
    let out = tokio::time::timeout(ZMX_LIST_TIMEOUT, zmx(cfg)?.arg("list").output())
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

/// The agent's cache directory (DESIGN §4). A launch without one removes
/// any value inherited from demid's own environment.
pub(crate) const CACHE_ENV: &str = "DEMI_CACHE_DIR";

fn exec_argv(
    mut helper: Vec<String>,
    lock: &std::path::Path,
    exit: &std::path::Path,
    child: Vec<String>,
) -> Vec<String> {
    helper.extend([
        ATTACH_EXEC_LOCK_FLAG.into(),
        lock.to_string_lossy().into_owned(),
        ATTACH_EXEC_EXIT_FLAG.into(),
        exit.to_string_lossy().into_owned(),
        ATTACH_EXEC_SEPARATOR.into(),
    ]);
    helper.extend(child);
    helper
}

pub(crate) async fn create(
    cfg: &Config,
    rec: &AgentRecord,
    lease: &Lease,
    places: &crate::config::Places,
) -> Result<()> {
    demi_shim::private_dir(&cfg.paths.zmx_dir())?;
    let env = env(cfg, rec, false, places);
    let unset = unset(cfg, places, &env);
    // The helper takes the same lock as the RPC shim: one writer at a time.
    let helper = exec_argv(
        cfg.exec.clone(),
        &cfg.paths
            .agent_dir(&rec.id)
            .join(demi_shim::paths::SHIM_LOCK),
        &lease.exit,
        argv(cfg, rec, false)?,
    );
    let mut c = zmx(cfg)?;
    for name in &unset {
        c.env_remove(name);
    }
    c.current_dir(&rec.cwd)
        .envs(env)
        .env_remove("DEMI_HEADLESS")
        .arg("attach")
        .arg("--labels")
        .arg(format!("demi_agent={}", rec.id))
        .arg(&lease.status.zmx_session)
        .args(helper);
    let out = tokio::time::timeout(ZMX_CREATE_TIMEOUT, c.output())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::test_support::{daemon, record};
    use demi_protocol::agent::Role;
    use demi_protocol::attach::ATTACH_EXEC_COMMAND;

    #[test]
    fn attach_exec_flags_precede_the_exact_pi_argv_after_separator() {
        let helper = exec_argv(
            vec!["demi".into(), ATTACH_EXEC_COMMAND.into()],
            std::path::Path::new("agent dir/shim.lock"),
            std::path::Path::new("agent dir/attach.exit"),
            vec![
                "pi".into(),
                "--model".into(),
                "provider/model".into(),
                "--lock".into(),
                "child-value".into(),
            ],
        );
        assert_eq!(
            helper,
            [
                "demi",
                "attach-exec",
                "--lock",
                "agent dir/shim.lock",
                "--exit",
                "agent dir/attach.exit",
                "--",
                "pi",
                "--model",
                "provider/model",
                "--lock",
                "child-value",
            ]
        );
    }

    #[test]
    fn launch_env_preserves_role_labels_in_headless_and_attached_launches() {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        for (role, expected_role) in [(Role::Worker, "worker"), (Role::Director, "director")] {
            let mut rec = record("A1".into());
            rec.role = role;
            rec.spec.role = role;
            // Demi's actual identity still wins over dispatch's environment.
            rec.spec.env.insert("DEMI_ROLE".into(), "spoof".into());
            for headless in [true, false] {
                let env = env(&d.cfg, &rec, headless, &Default::default());
                assert_eq!(env["DEMI_ROLE"], expected_role);
                assert_eq!(env["DEMI_AGENT_ID"], rec.id.0);
                assert_eq!(env["DEMI_HEADLESS"], if headless { "1" } else { "" });
            }
        }
    }
}
