//! A single writer lock and a durable veto that survives an unproved writer exit.
//!
//! Hold `shim.lock` while checking, arming, or resolving the current generation.
//! A new generation may replace the pointer only after the old one's proof is
//! durable. Never delete the lock inode, including during a handoff.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use nix::libc;

const MAY_START: &str = "writer.may-start";
const MAX_GENERATION: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    NoSpawn,
    Reaped,
    GroupGone,
    OwnerVerifiedStopped,
}

impl Proof {
    fn as_str(self) -> &'static str {
        match self {
            Self::NoSpawn => "no-spawn",
            Self::Reaped => "reaped",
            Self::GroupGone => "group-gone",
            Self::OwnerVerifiedStopped => "owner-verified-stopped",
        }
    }
}

pub fn lock_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join(crate::paths::SHIM_LOCK)
}

fn blocked(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, message.into())
}

fn lock(file: File) -> io::Result<File> {
    loop {
        // Close, never unlock: the guard inherits this open file description.
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => return Err(blocked("shim.lock held")),
            Err(TryLockError::Error(e)) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

fn open_lock(agent_dir: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(lock_path(agent_dir))?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a shim.lock file",
        ));
    }
    Ok(file)
}

/// Raw, nonblocking flock; use `acquire` if the caller intends to start a writer.
pub fn try_lock(agent_dir: &Path) -> io::Result<File> {
    lock(open_lock(agent_dir, true)?)
}

/// Recovery must never manufacture a missing lock inode.
pub(crate) fn lock_existing(agent_dir: &Path) -> io::Result<File> {
    lock(open_lock(agent_dir, false)?)
}

/// A lock-only liveness probe. A free lock does NOT imply it is safe to write.
pub fn held(agent_dir: &Path) -> io::Result<bool> {
    let file = match open_lock(agent_dir, false) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    match lock(file) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(true),
        Err(error) => Err(error),
    }
}

/// Acquire the common writer lock and reject an unresolved generation.
pub fn acquire(agent_dir: &Path) -> io::Result<File> {
    let lock = try_lock(agent_dir)?;
    check(&lock, agent_dir)?;
    Ok(lock)
}

pub(crate) fn validate_lock(lock: &File, agent_dir: &Path) -> io::Result<()> {
    let actual = lock.metadata()?;
    let expected = fs::symlink_metadata(lock_path(agent_dir))?;
    if expected.is_file() && (actual.dev(), actual.ino()) == (expected.dev(), expected.ino()) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not this agent's shim.lock",
        ))
    }
}

/// The caller must already hold the flock on the supplied file.
pub fn check(lock: &File, agent_dir: &Path) -> io::Result<()> {
    validate_lock(lock, agent_dir)?;
    if let Some(generation) = active_generation(agent_dir)?
        && proof(agent_dir, &generation)?.is_none()
    {
        return Err(blocked(format!("unresolved writer fence for {generation}")));
    }
    Ok(())
}

pub(crate) fn validate_generation(generation: &str) -> io::Result<()> {
    if generation.is_empty()
        || generation.len() > MAX_GENERATION
        || !generation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid writer generation",
        ));
    }
    Ok(())
}

pub(crate) fn read_bounded(path: &Path, limit: usize) -> io::Result<Option<String>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular writer record",
        ));
    }
    let mut record = String::new();
    file.take((limit + 1) as u64).read_to_string(&mut record)?;
    if record.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized writer record",
        ));
    }
    Ok(Some(record))
}

/// The durable may-start pointer, including completed generations.
pub fn active_generation(agent_dir: &Path) -> io::Result<Option<String>> {
    read_bounded(&agent_dir.join(MAY_START), MAX_GENERATION + 1)?
        .map(|record| {
            let generation = record.strip_suffix('\n').ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid writer may-start pointer",
                )
            })?;
            validate_generation(generation)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            Ok(generation.to_owned())
        })
        .transpose()
}

fn proof_path(agent_dir: &Path, generation: &str) -> PathBuf {
    agent_dir.join(format!("writer.{generation}.proof"))
}

/// Inspect an exact generation regardless of what generation is currently armed.
pub fn proof(agent_dir: &Path, generation: &str) -> io::Result<Option<Proof>> {
    validate_generation(generation)?;
    let Some(text) = read_bounded(&proof_path(agent_dir, generation), MAX_GENERATION + 32)? else {
        return Ok(None);
    };
    for kind in [
        Proof::NoSpawn,
        Proof::Reaped,
        Proof::GroupGone,
        Proof::OwnerVerifiedStopped,
    ] {
        if matches!(kind, Proof::GroupGone | Proof::OwnerVerifiedStopped)
            && !generation.starts_with("headless-")
        {
            continue;
        }
        if text == format!("{generation} {}\n", kind.as_str()) {
            return Ok(Some(kind));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid writer proof for {generation}"),
    ))
}

/// Durably mark this generation as allowed to start. Do not start a process
/// until this succeeds. The caller must hold the lock and never reuse an ID.
pub fn arm(lock: &File, agent_dir: &Path, generation: &str) -> io::Result<()> {
    validate_generation(generation)?;
    check(lock, agent_dir)?;
    if proof(agent_dir, generation)?.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "writer generation already used",
        ));
    }
    write_atomic(
        &agent_dir.join(MAY_START),
        format!("{generation}\n").as_bytes(),
    )
}

/// Publish proof before releasing the lock. Only call when the writer is known
/// never to have started, or has been cleaned up and reaped.
pub fn resolve(lock: &File, agent_dir: &Path, generation: &str, kind: Proof) -> io::Result<()> {
    validate_generation(generation)?;
    validate_lock(lock, agent_dir)?;
    if active_generation(agent_dir)?.as_deref() != Some(generation) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "writer proof for inactive generation",
        ));
    }
    if let Some(previous) = proof(agent_dir, generation)?
        && previous != kind
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "conflicting writer proofs",
        ));
    }
    write_atomic(
        &proof_path(agent_dir, generation),
        format!("{generation} {}\n", kind.as_str()).as_bytes(),
    )
}

/// Atomic, durable replace in the same directory; also used for attach records.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let dir = File::open(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    dir.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_fence_requires_exact_proof_after_lock_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        assert!(!held(path).unwrap());
        let lock = acquire(path).unwrap();
        arm(&lock, path, "headless-7").unwrap();
        let first = File::open(path.join(MAY_START)).unwrap();
        assert_eq!(first.metadata().unwrap().mode() & 0o777, 0o600);
        assert!(held(path).unwrap());
        assert!(resolve(&lock, path, "headless-6", Proof::Reaped).is_err());
        drop(lock);
        assert!(!held(path).unwrap());
        assert_eq!(acquire(path).unwrap_err().kind(), io::ErrorKind::WouldBlock);

        let lock = try_lock(path).unwrap();
        resolve(&lock, path, "headless-7", Proof::Reaped).unwrap();
        arm(&lock, path, "attach-a").unwrap();
        assert_ne!(
            first.metadata().unwrap().ino(),
            path.join(MAY_START).metadata().unwrap().ino()
        );
        assert_eq!(
            active_generation(path).unwrap().as_deref(),
            Some("attach-a")
        );
        assert_eq!(proof(path, "headless-7").unwrap(), Some(Proof::Reaped));
        assert_eq!(proof(path, "attach-a").unwrap(), None);
        resolve(&lock, path, "attach-a", Proof::NoSpawn).unwrap();
        assert!(arm(&lock, path, "headless-7").is_err());
        drop(lock);
        assert!(acquire(path).is_ok());
    }

    #[test]
    fn malformed_pointer_and_wrong_generation_proof_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        write_atomic(&path.join(MAY_START), b"../../wrong\n").unwrap();
        assert_eq!(
            acquire(path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        write_atomic(&path.join(MAY_START), b"headless-2\n").unwrap();
        write_atomic(&proof_path(path, "headless-2"), b"headless-1 reaped\n").unwrap();
        assert_eq!(
            acquire(path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn closing_one_copy_does_not_unlock_the_open_description() {
        let dir = tempfile::tempdir().unwrap();
        let lock = acquire(dir.path()).unwrap();
        let successor = lock.try_clone().unwrap();
        drop(lock);
        assert!(held(dir.path()).unwrap());
        drop(successor);
        assert!(!held(dir.path()).unwrap());
    }
}
