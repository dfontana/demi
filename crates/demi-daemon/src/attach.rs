//! zmx handoff primitives. All subprocess waits are asynchronous, bounded,
//! and never run with the caller's ZMX_SESSION. See ATTACH.md for the host API.
use crate::{
    daemon::{Config, Daemon},
    registry::AgentRecord,
    util::{Result, ctx, now, ulid},
    writer::{self, Proof},
};
use demi_adapters::driver::Launch;
use demi_protocol::agent::McpSel;
use demi_protocol::attach::{
    ATTACH_EXEC_EXIT_FLAG, ATTACH_EXEC_LOCK_FLAG, ATTACH_EXEC_SEPARATOR, AttachResult,
    AttachStatus, LeaseState,
};
use demi_protocol::{env, ids::AgentId};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap, fs, io::ErrorKind, path::PathBuf, process::Stdio, time::Duration,
};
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
            exit: dir.join(format!("attach.{token}.exit")),
            force,
            since: None,
        }
    }
    fn authority(&self) -> PathBuf {
        self.exit.with_extension("authority")
    }

    fn generation(&self) -> String {
        format!("attach-{}", self.status.lease_id)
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

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReturnProof {
    Busy,
    NoSpawn,
    Reaped,
    Unproven,
}

/// Prepare exactly one generation under the same flock as the headless shim.
/// The caller must persist Attached AFTER this and BEFORE invoking zmx.
/// Releasing on restart therefore means no zmx command could have begun.
pub(crate) fn arm(cfg: &Config, id: &AgentId, lease: &Lease) -> Result<bool> {
    let dir = cfg.paths.agent_dir(id);
    let lock = match writer::try_lock(&dir) {
        Ok(lock) => lock,
        Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(false),
        Err(e) => return Err(format!("attach lock: {e}")),
    };
    writer::check(&lock, &dir).map_err(ctx("attach writer check"))?;
    match fs::read(lease.authority()) {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("read attach authority: {e}")),
        Ok(_) => return Err("attach generation already has authority".into()),
    }
    writer::write_atomic(&lease.authority(), b"armed\n").map_err(ctx("arm attach authority"))?;
    Ok(true)
}

/// A negative zmx observation is not a writer observation. Take the flock
/// and durably revoke this generation before allowing either a replacement
/// writer or a successful manual release. A delayed helper must recheck this
/// exact authority under the same lock before it can publish MAY_START.
pub(crate) fn revoke(cfg: &Config, id: &AgentId, lease: &Lease) -> Result<ReturnProof> {
    let dir = cfg.paths.agent_dir(id);
    let lock = match writer::try_lock(&dir) {
        Ok(lock) => lock,
        Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(ReturnProof::Busy),
        Err(e) => return Err(format!("attach lock: {e}")),
    };
    let path = lease.authority();
    let authority = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("read attach authority: {e}")),
    };
    let proof = writer::proof(&dir, &lease.generation());
    let clean = writer::check(&lock, &dir).is_ok();
    // The common MAY_START record has to be durable before spawn and isn't
    // cleared until after durable proof, so clean + armed + no proof is positive
    // evidence that no helper got that far, not just that the flock is free.
    let revoked_without_spawn = authority == b"revoked_no_spawn\n"
        || (authority == b"armed\n" && matches!(proof, Ok(None)) && clean);
    let revoked = if revoked_without_spawn {
        &b"revoked_no_spawn\n"[..]
    } else {
        &b"revoked\n"[..]
    };
    let outcome = if !clean {
        ReturnProof::Unproven
    } else {
        match proof {
            Ok(Some(Proof::Reaped)) => ReturnProof::Reaped,
            Ok(Some(Proof::NoSpawn)) => ReturnProof::NoSpawn,
            Ok(None) if revoked_without_spawn => ReturnProof::NoSpawn,
            _ => ReturnProof::Unproven,
        }
    };
    // If a previous write failed after renaming, visibility alone doesn't
    // prove revocation is durable. Sync again before saying it's safe.
    if authority != revoked || outcome != ReturnProof::Unproven {
        writer::write_atomic(&path, revoked).map_err(ctx("revoke attach authority"))?;
    }
    if clean {
        proof.map_err(ctx("read attach writer proof"))?;
    }
    Ok(outcome)
}

/// The harness argv for `rec`, headless or for the interactive TUI.
pub(crate) fn argv(cfg: &Config, rec: &AgentRecord, headless: bool) -> Result<Vec<String>> {
    cfg.harness.argv(&Launch {
        agent: &rec.id,
        role: rec.role,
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
    env.remove(env::CACHE_DIR);
    if let Some(cache) = &places.cache {
        env.insert(env::CACHE_DIR.into(), cache.to_string_lossy().into_owned());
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
    env.insert(env::AGENT_ID.into(), rec.id.0.clone());
    env.insert(env::ROLE.into(), rec.role.as_str().into());
    env.insert(env::DEPTH.into(), rec.depth.to_string());
    env.insert(
        env::SOCKET.into(),
        cfg.paths.socket().to_string_lossy().into_owned(),
    );
    env.insert(
        env::RUNTIME_DIR.into(),
        cfg.paths.runtime.to_string_lossy().into_owned(),
    );
    // The shim inherits the daemon env. Empty values prevent parent markers leaking.
    env.insert(
        env::PARENT_ID.into(),
        rec.parent_id
            .as_ref()
            .map(|p| p.0.clone())
            .unwrap_or_default(),
    );
    env.insert(env::HEADLESS.into(), if headless { "1" } else { "" }.into());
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
    std::iter::once(env::CACHE_DIR.to_owned())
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

async fn run_zmx(
    mut c: Command,
    timeout: std::time::Duration,
    verb: &str,
    timed_out: &str,
) -> Result<std::process::Output> {
    let child = c
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(ctx(&format!("zmx {verb}")))?;
    wait_zmx(child, timeout, verb, timed_out).await
}

async fn wait_zmx(
    child: tokio::process::Child,
    timeout: Duration,
    verb: &str,
    timed_out: &str,
) -> Result<std::process::Output> {
    let out = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| format!("zmx {verb} {timed_out}"))?
        .map_err(ctx(&format!("zmx {verb}")))?;
    if !out.status.success() {
        return Err(format!(
            "zmx {verb}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(out)
}

pub(crate) async fn exists(cfg: &Config, name: &str) -> Result<bool> {
    let mut c = zmx(cfg)?;
    c.arg("list");
    let out = run_zmx(c, ZMX_LIST_TIMEOUT, "list", "timed out").await?;
    // Match the whole name= token, never an id prefix or command substring.
    let name = format!("name={name}");
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.split_whitespace().any(|t| t == name)))
}

fn exec_argv(
    mut helper: Vec<String>,
    lock: &std::path::Path,
    exit: &std::path::Path,
    authority: &std::path::Path,
    child: Vec<String>,
) -> Vec<String> {
    helper.extend([
        ATTACH_EXEC_LOCK_FLAG.into(),
        lock.to_string_lossy().into_owned(),
        ATTACH_EXEC_EXIT_FLAG.into(),
        exit.to_string_lossy().into_owned(),
        "--authority".into(),
        authority.to_string_lossy().into_owned(),
        ATTACH_EXEC_SEPARATOR.into(),
    ]);
    helper.extend(child);
    helper
}

pub(crate) async fn create(
    d: &Daemon,
    rec: &AgentRecord,
    lease: &Lease,
    places: &crate::config::Places,
) -> Result<()> {
    let cfg = &d.cfg;
    crate::paths::private_dir(&cfg.paths.zmx_dir())?;
    let env = env(cfg, rec, false, places);
    let unset = unset(cfg, places, &env);
    // The helper takes the same lock as the RPC shim: one writer at a time.
    let helper = exec_argv(
        cfg.exec.clone(),
        &writer::lock_path(&cfg.paths.agent_dir(&rec.id)),
        &lease.exit,
        &lease.authority(),
        argv(cfg, rec, false)?,
    );
    let mut c = zmx(cfg)?;
    for name in &unset {
        c.env_remove(name);
    }
    c.current_dir(&rec.cwd)
        .envs(env)
        .env_remove(env::HEADLESS)
        .env_remove("ZMX_SESSION")
        .env("ZMX_DIR", cfg.paths.zmx_dir())
        .arg("attach")
        .arg("--labels")
        .arg(format!("demi_agent={}", rec.id))
        .arg(&lease.status.zmx_session)
        .args(helper);
    let child = {
        let _admission = d.admission.lock().unwrap();
        d.require_open()?;
        c.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(ctx("zmx create"))?
    };
    wait_zmx(
        child,
        ZMX_CREATE_TIMEOUT,
        "create",
        "timed out (lease retained until reconciled)",
    )
    .await
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::test_support::{record, scratch_daemon};
    use demi_protocol::agent::Role;
    use demi_protocol::attach::ATTACH_EXEC_COMMAND;

    #[test]
    fn attach_exec_flags_precede_the_exact_pi_argv_after_separator() {
        let helper = exec_argv(
            vec!["demi".into(), ATTACH_EXEC_COMMAND.into()],
            std::path::Path::new("agent dir/shim.lock"),
            std::path::Path::new("agent dir/attach.exit"),
            std::path::Path::new("agent dir/attach.authority"),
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
                "--authority",
                "agent dir/attach.authority",
                "--",
                "pi",
                "--model",
                "provider/model",
                "--lock",
                "child-value",
            ]
        );
    }

    fn attach_sandbox(d: &Daemon) -> (AgentRecord, Lease, PathBuf) {
        let rec = record("A1".into());
        let dir = d.cfg.paths.agent_dir(&rec.id);
        crate::util::private_dirs(&dir).unwrap();
        let lease = Lease::new(&d.cfg, &rec, false);
        (rec, lease, dir)
    }

    #[test]
    fn crash_before_zmx_create_revokes_unstarted_generation() {
        let (_temp, d) = scratch_daemon();
        let (rec, lease, dir) = attach_sandbox(&d);
        assert!(arm(&d.cfg, &rec.id, &lease).unwrap());
        // Attached committed but zmx never ran (or listing precedes a late launch).
        assert_eq!(
            revoke(&d.cfg, &rec.id, &lease).unwrap(),
            ReturnProof::NoSpawn
        );
        assert_eq!(fs::read(lease.authority()).unwrap(), b"revoked_no_spawn\n");
        assert!(arm(&d.cfg, &rec.id, &lease).is_err());
        assert_eq!(
            revoke(&d.cfg, &rec.id, &lease).unwrap(),
            ReturnProof::NoSpawn
        );
        assert!(writer::acquire(&dir).is_ok());
    }

    #[test]
    fn absence_after_late_launch_requires_proof_even_if_lock_is_free() {
        let (_temp, d) = scratch_daemon();
        let (rec, lease, dir) = attach_sandbox(&d);
        assert!(arm(&d.cfg, &rec.id, &lease).unwrap());
        let helper_lock = writer::acquire(&dir).unwrap();
        writer::arm(&helper_lock, &dir, &lease.generation()).unwrap();
        assert_eq!(revoke(&d.cfg, &rec.id, &lease).unwrap(), ReturnProof::Busy);
        assert_eq!(fs::read(lease.authority()).unwrap(), b"armed\n");

        // A killed helper's lock is free, and zmx may have disappeared, but
        // without resolution there could be a surviving interactive writer.
        drop(helper_lock);
        assert_eq!(
            revoke(&d.cfg, &rec.id, &lease).unwrap(),
            ReturnProof::Unproven
        );
        assert_eq!(fs::read(lease.authority()).unwrap(), b"revoked\n");
        assert_eq!(
            revoke(&d.cfg, &rec.id, &lease).unwrap(),
            ReturnProof::Unproven
        );
        assert!(writer::acquire(&dir).is_err());
    }

    #[test]
    fn revoking_a_reaped_generation_preserves_positive_proof_for_return() {
        let (_temp, d) = scratch_daemon();
        let (rec, lease, dir) = attach_sandbox(&d);
        assert!(arm(&d.cfg, &rec.id, &lease).unwrap());
        let helper_lock = writer::acquire(&dir).unwrap();
        writer::arm(&helper_lock, &dir, &lease.generation()).unwrap();
        writer::resolve(&helper_lock, &dir, &lease.generation(), Proof::Reaped).unwrap();
        drop(helper_lock);
        assert_eq!(
            revoke(&d.cfg, &rec.id, &lease).unwrap(),
            ReturnProof::Reaped
        );
        assert_eq!(fs::read(lease.authority()).unwrap(), b"revoked\n");
        assert!(writer::acquire(&dir).is_ok());
    }

    #[test]
    fn a_legacy_exit_file_without_generation_proof_never_releases() {
        let (_temp, d) = scratch_daemon();
        let (rec, mut lease, _dir) = attach_sandbox(&d);
        lease.status.state = LeaseState::Attached;
        fs::write(&lease.exit, b"{\"code\":0,\"signal\":null}\n").unwrap();
        assert_eq!(
            revoke(&d.cfg, &rec.id, &lease).unwrap(),
            ReturnProof::Unproven
        );
        assert_eq!(fs::read(lease.authority()).unwrap(), b"revoked\n");
    }

    #[test]
    fn launch_env_preserves_role_labels_in_headless_and_attached_launches() {
        let (_temp, d) = scratch_daemon();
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
