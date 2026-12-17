//! Exceptional writer proof, only from targeted owner resume. No process
//! names, command-line searches, signals, adoption, or automatic replay.
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use demi_protocol::agent::{HarnessId, Lifecycle, SessionRef};
use demi_protocol::attach::LeaseState;
use nix::errno::Errno;
use nix::sys::signal::{kill, killpg};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};

use crate::daemon::Daemon;
use crate::registry::AgentRecord;
use crate::util::{Result, ctx};
use crate::writer::{self, Proof};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    domain: Option<ProcessDomain>,
    generation: String,
    lock_dev: u64,
    lock_ino: u64,
    pid: i32,
    pgid: i32,
}

// Numeric PIDs alone are not portable between process namespaces or hosts.
// Absence of the native handles disables recovery, never a normal launch.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
enum ProcessDomain {
    Linux { boot: String, dev: u64, ino: u64 },
    Mac { boot: String },
}

fn boot_uuid(text: &str) -> Option<String> {
    let value = text.trim();
    (value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        }))
    .then(|| value.into())
}

fn process_domain() -> Option<ProcessDomain> {
    match rustix::system::uname().sysname().to_bytes() {
        b"Linux" => {
            let ns = std::fs::metadata("/proc/self/ns/pid").ok()?;
            let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
            Some(ProcessDomain::Linux {
                boot: boot_uuid(&boot)?,
                dev: ns.dev(),
                ino: ns.ino(),
            })
        }
        b"Darwin" => {
            // Native macOS has no PID namespaces. The boot-session UUID binds
            // the numeric witness to this kernel, not just a hostname.
            let out = std::process::Command::new("/usr/sbin/sysctl")
                .args(["-n", "kern.bootsessionuuid"])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            Some(ProcessDomain::Mac {
                boot: boot_uuid(std::str::from_utf8(&out.stdout).ok()?)?,
            })
        }
        _ => None,
    }
}

pub(crate) fn witness(lock: &File, dir: &Path, generation: &str, child: u32) -> io::Result<()> {
    let meta = lock.metadata()?;
    let pid = i32::try_from(child).map_err(io::Error::other)?;
    let record = Group {
        domain: process_domain(),
        generation: generation.into(),
        lock_dev: meta.dev(),
        lock_ino: meta.ino(),
        // Command::process_group(0) set the group in the child before exec.
        pid,
        pgid: pid,
    };
    writer::write_atomic(
        &dir.join(format!("writer.{generation}.group.json")),
        &serde_json::to_vec(&record)?,
    )
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Attestation {
    agent_id: String,
    generation: String,
    session_file: PathBuf,
    lock_dev: u64,
    lock_ino: u64,
    finding: String,
}

fn evidence(
    lock: &File,
    dir: &Path,
    generation: &str,
    id: &str,
    session: &Path,
    direct: bool,
) -> Result<Proof> {
    let meta = lock.metadata().map_err(ctx("read writer lock identity"))?;
    let record = |suffix: &str| {
        writer::read_bounded(
            &dir.join(format!("writer.{generation}.{suffix}.json")),
            32 * 1024,
        )
        .map_err(ctx("read writer identity"))
    };
    if let Some(raw) = record("group")? {
        let g: Group = serde_json::from_str(&raw).map_err(ctx("invalid writer group"))?;
        if g.generation != generation
            || (g.lock_dev, g.lock_ino) != (meta.dev(), meta.ino())
            || g.pid <= 1
            || g.pid != g.pgid
        {
            return Err("writer group identity mismatch".into());
        }
        if !direct {
            return Err("custom harness command; writer may have detached".into());
        }
        if g.domain.is_none() || g.domain != process_domain() {
            return Err("original process domain unavailable or changed; fence retained".into());
        }
        let pid = Pid::from_raw(g.pid);
        if kill(pid, None) != Err(Errno::ESRCH) || killpg(pid, None) != Err(Errno::ESRCH) {
            return Err("previous writer PID or group is live, reused, or inaccessible".into());
        }
        return Ok(Proof::GroupGone);
    }
    // A legacy fence has no PID. Only a separately verified offline cutover
    // can supply this evidence; an available lock alone proves nothing.
    let raw = record("owner-attestation")?.ok_or(
        "previous writer has no group witness or verified offline cutover; fence retained",
    )?;
    let found: Attestation =
        serde_json::from_str(&raw).map_err(ctx("invalid owner attestation"))?;
    let expected = Attestation {
        agent_id: id.into(),
        generation: generation.into(),
        session_file: session.into(),
        lock_dev: meta.dev(),
        lock_ino: meta.ino(),
        finding: "owner-verified-stopped".into(),
    };
    if found != expected {
        return Err("owner attestation does not match this writer".into());
    }
    Ok(Proof::OwnerVerifiedStopped)
}

pub(crate) fn targeted(d: &Daemon, observed: &AgentRecord, n: u32) -> Result<()> {
    let dir = d.cfg.paths.agent_dir(&observed.id);
    let active = writer::active_generation(&dir).map_err(ctx("read writer fence"))?;
    let Some(generation) = active else {
        return Ok(());
    };
    if writer::proof(&dir, &generation)
        .map_err(ctx("read writer proof"))?
        .is_some()
    {
        return Ok(());
    }
    let lock = writer::lock_existing(&dir).map_err(ctx("lock unresolved writer"))?;
    writer::validate_lock(&lock, &dir).map_err(ctx("verify writer lock"))?;
    let rec = d.reg.require_agent(&observed.id)?;
    let latest = d.reg.latest_launch(&rec.id)?;
    let conversation = d.reg.conversation(&rec.id)?;
    let canonical = crate::agent::conversation_session(
        d.cfg.harness.new_session(&rec.id),
        conversation.generation,
    )?;
    if n < conversation.first_launch
        || generation != format!("headless-{n}")
        || writer::active_generation(&dir)
            .map_err(ctx("recheck writer fence"))?
            .as_ref()
            != Some(&generation)
        || !latest.is_some_and(|l| l.n == n && l.exit.is_none())
        || !matches!(rec.lifecycle, Lifecycle::Interrupted { .. })
        || rec.stop_intent.is_some()
        || rec.harness != HarnessId::Pi
        || rec.session_ref != observed.session_ref
        || rec.session_ref != canonical
        || d.reg
            .lease(&rec.id)?
            .is_some_and(|l| l.status.state != LeaseState::Completed)
    {
        return Err("interrupted headless launch identity is ambiguous; fence retained".into());
    }
    let SessionRef::Pi { session_file } = &rec.session_ref else {
        return Err("not a Pi session".into());
    };
    #[derive(Deserialize)]
    struct Manifest {
        argv: Vec<String>,
        cwd: PathBuf,
    }
    let raw = writer::read_bounded(&dir.join(crate::paths::launch_json(n)), 1 << 20)
        .map_err(ctx("read launch manifest"))?
        .ok_or("missing launch manifest")?;
    let manifest: Manifest = serde_json::from_str(&raw).map_err(ctx("invalid launch manifest"))?;
    if manifest.cwd != rec.cwd
        || !demi_adapters::pi::matches_headless_session(&manifest.argv, session_file)
    {
        return Err("launch manifest does not match registered Pi session; fence retained".into());
    }
    if writer::proof(&dir, &generation)
        .map_err(ctx("recheck writer proof"))?
        .is_none()
    {
        let direct = d.cfg.harness.direct_pi()
            && manifest.argv.iter().take(4).map(String::as_str).eq([
                "pi",
                "--mode",
                "rpc",
                "--session",
            ]);
        let proof = evidence(&lock, &dir, &generation, &rec.id.0, session_file, direct)?;
        writer::resolve(&lock, &dir, &generation, proof).map_err(ctx("record writer recovery"))?;
        eprintln!(
            "demid: {}: targeted resume resolved {generation}: {proof:?}",
            rec.id
        );
    }
    Ok(())
}
