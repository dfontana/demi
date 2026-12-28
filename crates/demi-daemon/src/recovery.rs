//! Exceptional writer proof, only from targeted owner resume. No process
//! names, command-line searches, terminating signals, adoption, or replay.
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use demi_protocol::agent::{HarnessId, Lifecycle, SessionRef};
use demi_protocol::attach::LeaseState;
use demi_protocol::daemon::{ResumeResult, WriterReview};
use nix::errno::Errno;
use nix::sys::signal::{kill, killpg};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::daemon::Daemon;
use crate::registry::AgentRecord;
use crate::util::{Result, ctx};
use crate::writer::{self, Proof};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    domain: Option<ProcessDomain>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    machine: Option<String>,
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

impl ProcessDomain {
    fn boot(&self) -> Option<String> {
        match self {
            Self::Linux { boot, .. } | Self::Mac { boot } => boot_uuid(boot),
        }
    }

    fn same_platform(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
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
        })
        && value.bytes().any(|b| !matches!(b, b'0' | b'-')))
    .then(|| value.to_ascii_lowercase())
}

fn machine_digest(domain: &ProcessDomain, text: &str) -> Option<String> {
    let value = text.trim();
    let (platform, normalized) = match domain {
        ProcessDomain::Linux { .. }
            if value.len() == 32
                && value.bytes().all(|b| b.is_ascii_hexdigit())
                && value.bytes().any(|b| b != b'0') =>
        {
            ("linux", value.to_ascii_lowercase())
        }
        ProcessDomain::Mac { .. } => ("mac", boot_uuid(value)?),
        _ => return None,
    };
    // Persist only an application-scoped digest, not the machine identifier.
    Some(format!(
        "{:x}",
        Sha256::digest(format!("demi.writer-machine.v1\0{platform}\0{normalized}"))
    ))
}

fn current_machine(domain: &ProcessDomain) -> Option<String> {
    machine_digest(domain, &machine_uid::get().ok()?)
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
    let domain = process_domain();
    let machine = domain.as_ref().and_then(current_machine);
    let record = Group {
        domain,
        machine,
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

#[derive(Debug, PartialEq, Eq)]
enum GroupStatus {
    SameBoot,
    Rebooted,
    Review,
}

fn group_status(
    previous: &Group,
    current: &ProcessDomain,
    machine: Option<&str>,
) -> Result<GroupStatus> {
    let old = previous
        .domain
        .as_ref()
        .filter(|domain| domain.same_platform(current))
        .ok_or("original process domain unavailable or changed; fence retained")?;
    if matches!(old, ProcessDomain::Linux { ino: 0, .. }) {
        return Err("invalid original PID namespace; fence retained".into());
    }
    let old_boot = old
        .boot()
        .ok_or("invalid original boot identity; fence retained")?;
    let new_boot = current
        .boot()
        .ok_or("current boot identity unavailable; fence retained")?;
    if let Some(known) = &previous.machine {
        if known.len() != 64
            || !known
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err("invalid original machine identity; fence retained".into());
        }
        match machine {
            Some(current) if known != current => {
                return Err("writer machine identity changed; fence retained".into());
            }
            None if old_boot != new_boot => {
                return Err("current machine identity unavailable; fence retained".into());
            }
            _ => {}
        }
    }
    if old_boot != new_boot {
        // A reboot can change the Linux PID namespace inode. Never query the
        // old numeric PIDs in a different boot, regardless of inode equality.
        return Ok(if previous.machine.is_some() {
            GroupStatus::Rebooted
        } else {
            GroupStatus::Review
        });
    }
    if let (
        ProcessDomain::Linux { dev, ino, .. },
        ProcessDomain::Linux {
            dev: current_dev,
            ino: current_ino,
            ..
        },
    ) = (old, current)
        && (dev, ino) != (current_dev, current_ino)
    {
        return Err("original PID namespace changed; fence retained".into());
    }
    Ok(GroupStatus::SameBoot)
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

#[derive(Serialize)]
struct ReviewTarget<'a> {
    agent_id: &'a str,
    launch: u32,
    generation: &'a str,
    session_file: &'a Path,
    manifest: &'a str,
    lock_dev: u64,
    lock_ino: u64,
}

impl ReviewTarget<'_> {
    fn review(
        &self,
        group: &str,
        current: &ProcessDomain,
        machine: Option<&str>,
    ) -> Result<WriterReview> {
        // A state witness, not authority. Recomputed under the original lock
        // at confirmation and usable only by the exact owner Resume route.
        let binding = serde_json::to_vec(&(self, group, current, machine))
            .map_err(ctx("encode writer recovery review"))?;
        let mut digest = Sha256::new();
        digest.update(b"demi.writer-review.v1\0");
        digest.update(binding);
        Ok(WriterReview {
            launch: self.launch,
            token: format!("{:x}", digest.finalize()),
        })
    }
}

#[derive(Debug)]
enum Evidence {
    Proved(Proof),
    Review(WriterReview),
}

const STALE_REVIEW: &str = "Writer recovery review no longer matches; Resume again";

fn no_confirmation(confirm: Option<&WriterReview>) -> Result<()> {
    match confirm {
        None => Ok(()),
        Some(_) => Err(STALE_REVIEW.into()),
    }
}

fn checked_review(review: WriterReview, confirm: Option<&WriterReview>) -> Result<Evidence> {
    match confirm {
        None => Ok(Evidence::Review(review)),
        Some(confirm) if confirm == &review => Ok(Evidence::Proved(Proof::OwnerVerifiedStopped)),
        Some(_) => Err(STALE_REVIEW.into()),
    }
}

fn evidence(
    dir: &Path,
    target: &ReviewTarget<'_>,
    direct: bool,
    confirm: Option<&WriterReview>,
) -> Result<Evidence> {
    let ReviewTarget {
        agent_id,
        generation,
        session_file,
        lock_dev,
        lock_ino,
        ..
    } = *target;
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
            || (g.lock_dev, g.lock_ino) != (lock_dev, lock_ino)
            || g.pid <= 1
            || g.pid != g.pgid
        {
            return Err("writer group identity mismatch".into());
        }
        if !direct {
            return Err("custom harness command; writer may have detached".into());
        }
        let current =
            process_domain().ok_or("current process domain unavailable; fence retained")?;
        let machine = current_machine(&current);
        return match group_status(&g, &current, machine.as_deref())? {
            GroupStatus::SameBoot => {
                no_confirmation(confirm)?;
                let pid = Pid::from_raw(g.pid);
                if kill(pid, None) != Err(Errno::ESRCH) || killpg(pid, None) != Err(Errno::ESRCH) {
                    return Err(
                        "previous writer PID or group is live, reused, or inaccessible".into(),
                    );
                }
                Ok(Evidence::Proved(Proof::GroupGone))
            }
            GroupStatus::Rebooted => {
                no_confirmation(confirm)?;
                Ok(Evidence::Proved(Proof::Rebooted))
            }
            GroupStatus::Review => {
                checked_review(target.review(&raw, &current, machine.as_deref())?, confirm)
            }
        };
    }
    no_confirmation(confirm)?;
    // A legacy fence has no PID. Only a separately verified offline cutover
    // can supply this evidence; an available lock alone proves nothing.
    let raw = record("owner-attestation")?.ok_or(
        "previous writer has no group witness or verified offline cutover; fence retained",
    )?;
    let found: Attestation =
        serde_json::from_str(&raw).map_err(ctx("invalid owner attestation"))?;
    let expected = Attestation {
        agent_id: agent_id.into(),
        generation: generation.into(),
        session_file: session_file.into(),
        lock_dev,
        lock_ino,
        finding: "owner-verified-stopped".into(),
    };
    if found != expected {
        return Err("owner attestation does not match this writer".into());
    }
    Ok(Evidence::Proved(Proof::OwnerVerifiedStopped))
}

#[derive(Debug)]
pub(crate) enum ResumeError {
    Refused(String),
    Unconfirmed(String),
}

pub(crate) fn targeted(
    d: &Daemon,
    observed: &AgentRecord,
    n: u32,
    confirm: Option<&WriterReview>,
) -> std::result::Result<ResumeResult, ResumeError> {
    match prepare(d, observed, n, confirm).map_err(ResumeError::Refused)? {
        Prepared::Receipt(receipt) => Ok(receipt),
        Prepared::Resolve {
            lock,
            dir,
            generation,
            proof,
        } => {
            // A failed proof-write attempt can still have published the
            // record (for example if the directory sync failed after rename).
            writer::resolve(&lock, &dir, &generation, proof).map_err(|error| {
                ResumeError::Unconfirmed(format!("record writer recovery: {error}"))
            })?;
            eprintln!(
                "demid: {}: targeted resume resolved {generation}: {proof:?}",
                observed.id
            );
            Ok(ResumeResult {
                writer_review: None,
                recovered_after_reboot: proof == Proof::Rebooted
                    || (proof == Proof::OwnerVerifiedStopped && confirm.is_some()),
            })
        }
    }
}

enum Prepared {
    Receipt(ResumeResult),
    Resolve {
        lock: File,
        dir: PathBuf,
        generation: String,
        proof: Proof,
    },
}

/// All fallible work before the proof-write attempt is read-only. Carry the
/// original lock through to the write rather than checking again after drop.
fn prepare(
    d: &Daemon,
    observed: &AgentRecord,
    n: u32,
    confirm: Option<&WriterReview>,
) -> Result<Prepared> {
    let dir = d.cfg.paths.agent_dir(&observed.id);
    let active = writer::active_generation(&dir).map_err(ctx("read writer fence"))?;
    let Some(generation) = active else {
        no_confirmation(confirm)?;
        return Ok(Prepared::Receipt(ResumeResult::default()));
    };
    if writer::proof(&dir, &generation)
        .map_err(ctx("read writer proof"))?
        .is_some()
    {
        no_confirmation(confirm)?;
        return Ok(Prepared::Receipt(ResumeResult::default()));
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
        .is_some()
    {
        no_confirmation(confirm)?;
        return Ok(Prepared::Receipt(ResumeResult::default()));
    }
    let direct = d.cfg.harness.direct_pi()
        && manifest.argv.iter().take(4).map(String::as_str).eq([
            "pi",
            "--mode",
            "rpc",
            "--session",
        ]);
    let meta = lock.metadata().map_err(ctx("read writer lock identity"))?;
    let target = ReviewTarget {
        agent_id: &rec.id.0,
        launch: n,
        generation: &generation,
        session_file,
        manifest: &raw,
        lock_dev: meta.dev(),
        lock_ino: meta.ino(),
    };
    match evidence(&dir, &target, direct, confirm)? {
        Evidence::Review(review) => Ok(Prepared::Receipt(ResumeResult {
            writer_review: Some(review),
            recovered_after_reboot: false,
        })),
        Evidence::Proved(proof) => Ok(Prepared::Resolve {
            lock,
            dir,
            generation,
            proof,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT_A: &str = "abcd1234-1234-1234-1234-1234567890ab";
    const BOOT_B: &str = "abcd1234-1234-1234-1234-1234567890ac";

    fn linux(boot: &str, ino: u64) -> ProcessDomain {
        ProcessDomain::Linux {
            boot: boot.into(),
            dev: 2,
            ino,
        }
    }

    fn mac(boot: &str) -> ProcessDomain {
        ProcessDomain::Mac { boot: boot.into() }
    }

    fn group(domain: ProcessDomain) -> Group {
        Group {
            domain: Some(domain),
            machine: None,
            generation: "headless-7".into(),
            lock_dev: 1,
            lock_ino: 2,
            pid: 1234,
            pgid: 1234,
        }
    }

    #[test]
    fn boot_and_machine_ids_are_validated_and_normalized() {
        assert_eq!(
            boot_uuid(&format!("{}\n", BOOT_A.to_uppercase())),
            Some(BOOT_A.into())
        );
        assert!(boot_uuid("00000000-0000-0000-0000-000000000000").is_none());
        assert!(boot_uuid("not-a-valid-boot-id").is_none());
        let linux = linux(BOOT_A, 1);
        let mac = mac(BOOT_A);
        let machine = "abc12345678901234567890123456789";
        let linux_digest = machine_digest(&linux, machine).unwrap();
        assert_eq!(linux_digest.len(), 64);
        assert_ne!(linux_digest, machine);
        assert_eq!(
            machine_digest(&linux, &machine.to_uppercase()),
            Some(linux_digest)
        );
        assert!(machine_digest(&linux, &"0".repeat(32)).is_none());
        assert!(machine_digest(&linux, BOOT_A).is_none());
        assert!(machine_digest(&mac, machine).is_none());
        assert_eq!(
            machine_digest(&mac, &BOOT_A.to_uppercase()),
            machine_digest(&mac, BOOT_A)
        );
    }

    #[test]
    fn changed_boot_requires_known_matching_machine_or_exact_review() {
        for (old, current) in [
            (linux(BOOT_A, 1), linux(BOOT_B, 4)),
            (mac(BOOT_A), mac(BOOT_B)),
        ] {
            let mut g = group(old);
            let matching = "a".repeat(64);
            let foreign = "b".repeat(64);
            assert_eq!(
                group_status(&g, &current, None).unwrap(),
                GroupStatus::Review
            );
            assert_eq!(
                group_status(&g, &current, Some(&matching)).unwrap(),
                GroupStatus::Review
            );
            g.machine = Some(matching.clone());
            assert_eq!(
                group_status(&g, &current, Some(&matching)).unwrap(),
                GroupStatus::Rebooted
            );
            assert!(group_status(&g, &current, Some(&foreign)).is_err());
            assert!(group_status(&g, &current, None).is_err());
            g.machine = Some("malformed".into());
            assert!(group_status(&g, &current, Some(&matching)).is_err());
        }
    }

    #[test]
    fn same_boot_checks_namespace_and_never_offers_review() {
        let mut g = group(linux(BOOT_A, 1));
        let matching = "a".repeat(64);
        let foreign = "b".repeat(64);
        assert_eq!(
            group_status(&g, &linux(&BOOT_A.to_uppercase(), 1), None).unwrap(),
            GroupStatus::SameBoot
        );
        assert!(group_status(&g, &linux(BOOT_A, 2), None).is_err());
        assert!(group_status(&g, &mac(BOOT_B), None).is_err());
        g.machine = Some(matching);
        assert!(group_status(&g, &linux(BOOT_A, 1), Some(&foreign)).is_err());
        g.machine = None;
        g.domain = Some(linux(BOOT_A, 0));
        assert!(group_status(&g, &linux(BOOT_B, 2), None).is_err());
        g.domain = Some(linux("broken", 1));
        assert!(group_status(&g, &linux(BOOT_B, 2), None).is_err());
        g.domain = None;
        assert!(group_status(&g, &linux(BOOT_B, 2), None).is_err());
    }

    #[test]
    fn legacy_group_record_keeps_its_existing_shape() {
        let raw = format!(
            r#"{{"domain":{{"Mac":{{"boot":"{BOOT_A}"}}}},"generation":"headless-7","lock_dev":1,"lock_ino":2,"pid":1234,"pgid":1234}}"#
        );
        let legacy: Group = serde_json::from_str(&raw).unwrap();
        assert!(legacy.machine.is_none());
        assert_eq!(serde_json::to_string(&legacy).unwrap(), raw);
        assert_eq!(
            group_status(&legacy, &mac(BOOT_B), None).unwrap(),
            GroupStatus::Review
        );
    }

    #[test]
    fn owner_review_requires_exact_launch_token_and_current_state() {
        let target = ReviewTarget {
            agent_id: "agent-a",
            launch: 7,
            generation: "headless-7",
            session_file: Path::new("/session-a"),
            manifest: "manifest a",
            lock_dev: 1,
            lock_ino: 2,
        };
        let current = linux(BOOT_B, 1);
        let machine = "a".repeat(64);
        let review = target
            .review("group raw", &current, Some(&machine))
            .unwrap();
        assert!(
            matches!(checked_review(review.clone(), None).unwrap(), Evidence::Review(again) if again == review)
        );
        assert!(matches!(
            checked_review(review.clone(), Some(&review)).unwrap(),
            Evidence::Proved(Proof::OwnerVerifiedStopped)
        ));
        let other = WriterReview {
            launch: 8,
            token: review.token.clone(),
        };
        assert!(checked_review(review.clone(), Some(&other)).is_err());
        assert!(no_confirmation(Some(&review)).is_err());

        for changed in [
            ReviewTarget {
                agent_id: "agent-b",
                ..target
            },
            ReviewTarget {
                launch: 8,
                ..target
            },
            ReviewTarget {
                generation: "headless-8",
                ..target
            },
            ReviewTarget {
                session_file: Path::new("/session-b"),
                ..target
            },
            ReviewTarget {
                manifest: "manifest b",
                ..target
            },
            ReviewTarget {
                lock_dev: 2,
                ..target
            },
            ReviewTarget {
                lock_ino: 3,
                ..target
            },
        ] {
            let changed = changed
                .review("group raw", &current, Some(&machine))
                .unwrap();
            assert!(checked_review(changed, Some(&review)).is_err());
        }
        for changed in [
            target.review("group raw ", &current, Some(&machine)),
            target.review("group raw", &linux(BOOT_A, 1), Some(&machine)),
            target.review("group raw", &linux(BOOT_B, 2), Some(&machine)),
            target.review("group raw", &current, None),
        ] {
            assert!(checked_review(changed.unwrap(), Some(&review)).is_err());
        }
    }
}
