//! Native filesystem adapters for Demi.
//!
//! `readonly`, `registration`, and `file_edit` retain the older handle-pinned confined
//! workspace contract and may fail closed where platform primitives are unavailable.
//! `native_files` is the ADR-0005 ordinary OS-user adapter: cwd is only a starting context,
//! absolute/outside paths are allowed, and it is not confinement or a sandbox. Keep these
//! APIs and their authority claims distinct. Filesystem I/O is offloaded from async workers.

mod gitignore_policy;
mod managed_jj;
mod task_execution;

pub mod file_edit;
pub mod host;
pub mod native_files;
pub mod native_tools;
pub mod process;
pub mod readonly;
pub mod registration;
pub mod shell;
pub mod startup;

use std::fmt;
use std::path::Path;

/// Absolute upper bound on a single read; callers can request a smaller limit.
pub const MAX_READ_BYTES: usize = 1024 * 1024;

/// Generic denial; no failed path, OS error, root name, or file contents are exposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Denied;

impl fmt::Display for Denied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("workspace access denied or unavailable")
    }
}

impl std::error::Error for Denied {}

pub type Result<T> = std::result::Result<T, Denied>;

/// Result of a non-authoritative target inspection. Only the operation-time check grants access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetState {
    Missing,
    Regular { size: u64 },
}

/// A directory entry, not authority to open a file. Names must be resolved again at use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub directory: bool,
}

/// A bounded prefix from a confined regular, single-link file.
/// `truncated` means bytes remained after the returned prefix at read time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadPrefix {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

/// A validated relative name bound to its root, not an open parent directory or a
/// permission to use a past check. Re-resolved at every use, including after rename/swap.
pub struct PreparedTarget<'root> {
    workspace: &'root Workspace,
    relative: String,
}

/// Pinned directory identity. It never stores or returns an ambient path.
/// Moving/replacing the originally named root does not change which directory is granted.
pub struct Workspace {
    #[cfg(target_os = "linux")]
    root: std::os::fd::OwnedFd,
    #[cfg(target_os = "linux")]
    proc_fds: std::os::fd::OwnedFd,
}

impl Workspace {
    /// Linux identity of the actually pinned O_PATH directory, not a preliminary
    /// pathname stat. Fail closed without birth time, mount identity, or boot ID.
    pub(crate) fn root_identity(&self) -> Result<registration::RootIdentity> {
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{AtFlags, StatxFlags, statx};
            let required =
                StatxFlags::TYPE | StatxFlags::INO | StatxFlags::BTIME | StatxFlags::MNT_ID;
            let st = statx(
                &self.root,
                "",
                AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
                required,
            )
            .map_err(|_| Denied)?;
            if !registration::supported_identity(
                st.stx_mask,
                required.bits(),
                st.stx_ino,
                st.stx_mnt_id,
                st.stx_btime.tv_sec,
                st.stx_btime.tv_nsec,
            ) {
                return Err(Denied);
            }
            let boot =
                std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(|_| Denied)?;
            let boot = boot.trim();
            if boot.len() != 36
                || !boot.bytes().enumerate().all(|(i, c)| {
                    if [8, 13, 18, 23].contains(&i) {
                        c == b'-'
                    } else {
                        c.is_ascii_hexdigit()
                    }
                })
            {
                return Err(Denied);
            }
            Ok(registration::RootIdentity {
                boot: boot.to_owned(),
                mount: st.stx_mnt_id,
                dev_major: st.stx_dev_major,
                dev_minor: st.stx_dev_minor,
                inode: st.stx_ino,
                birth_seconds: st.stx_btime.tv_sec,
                birth_nanos: st.stx_btime.tv_nsec,
            })
        }
        #[cfg(target_os = "macos")]
        {
            Err(Denied)
        }
    }

    /// Select a root using a trusted host path. All components must be free of symlinks,
    /// and the target must be a directory. Host must decide *which* path is authorized; this call
    /// pins the opened directory, not a previously checked pathname.
    pub fn open(trusted_root: &Path) -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, open, openat2};
            // O_NOFOLLOW alone misses a root symlink when followed by '/' or '/.'.
            // Resolve the whole trusted path without symlinks in the same operation
            // that pins the directory. Root selection may cross mounts; accesses
            // beneath the selected root still enforce NO_XDEV below.
            let root = openat2(
                CWD,
                trusted_root,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
                ResolveFlags::NO_SYMLINKS,
            )
            .map_err(|_| Denied)?;
            // Require the kernel's beneath/no-symlink/no-mount-crossing resolution now;
            // never silently fall back to openat or canonicalize/open on old kernels.
            openat2(
                &root,
                ".",
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
                resolution(),
            )
            .map_err(|_| Denied)?;
            // Procfs is used only to turn an already-checked O_PATH inode into a
            // readable fd. Pin the real procfs directory, never an ambient fd path.
            let proc_fds = open(
                "/proc/self/fd",
                OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|_| Denied)?;
            require_procfs(&proc_fds)?;
            Ok(Self { root, proc_fds })
        }
        #[cfg(target_os = "macos")]
        {
            let _ = trusted_root;
            Err(Denied)
        }
    }

    /// Validate syntax and inspect the current target. Missing leaves are accepted only
    /// when their parent is an existing directory within the root; no directories/special
    /// files, symlinks (even dangling), or multi-link regular files are accepted as leaves.
    pub fn prepare(&self, relative: &str) -> Result<(PreparedTarget<'_>, TargetState)> {
        validate(relative)?;
        let state = self.inspect(relative)?;
        Ok((
            PreparedTarget {
                workspace: self,
                relative: relative.to_owned(),
            },
            state,
        ))
    }

    /// Inspect afresh; a past `Missing` or `Regular` result has no authority.
    pub fn inspect(&self, relative: &str) -> Result<TargetState> {
        validate(relative)?;
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{Mode, OFlags, openat2};
            match openat2(
                &self.root,
                relative,
                OFlags::PATH | OFlags::CLOEXEC,
                Mode::empty(),
                resolution(),
            ) {
                Ok(fd) => Ok(TargetState::Regular {
                    size: regular_size(&fd)?,
                }),
                Err(rustix::io::Errno::NOENT) => {
                    let (parent, _) = relative.rsplit_once('/').unwrap_or((".", relative));
                    // Re-resolve from root, not from a cached parent fd which may have
                    // been moved outside the workspace since validation.
                    openat2(
                        &self.root,
                        parent,
                        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                        Mode::empty(),
                        resolution(),
                    )
                    .map_err(|_| Denied)?;
                    Ok(TargetState::Missing)
                }
                Err(_) => Err(Denied),
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = relative;
            Err(Denied)
        }
    }

    /// Read a regular, single-link file with an enforced size limit; no path or fd escapes.
    /// Requires a pinned, verified procfs fd directory to reopen the checked O_PATH inode.
    /// `max_bytes` must be at most `MAX_READ_BYTES`. A concurrent growth beyond the limit
    /// fails instead of returning a truncated success. Data is not an atomic snapshot.
    pub fn read(&self, relative: &str, max_bytes: usize) -> Result<Vec<u8>> {
        validate(relative)?;
        if max_bytes > MAX_READ_BYTES {
            return Err(Denied);
        }
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{Mode, OFlags, openat2};
            // O_PATH has no driver/FIFO open effects. Check the inode *before*
            // opening it for read; an O_RDONLY open of a device is already too late.
            let pinned = openat2(
                &self.root,
                relative,
                OFlags::PATH | OFlags::CLOEXEC,
                Mode::empty(),
                resolution(),
            )
            .map_err(|_| Denied)?;
            let file = reopen_regular(&self.proc_fds, &pinned)?;
            checked_read(file, max_bytes, || {})
        }
        #[cfg(target_os = "macos")]
        {
            let _ = relative;
            Err(Denied)
        }
    }

    /// Read at most `max_bytes` from the start of a confined regular, single-link file.
    /// Unlike `read`, this is intended for bounded metadata discovery: it does not read
    /// or allocate the remainder. The complete file must still be at most `MAX_READ_BYTES`.
    pub fn read_prefix(&self, relative: &str, max_bytes: usize) -> Result<ReadPrefix> {
        validate(relative)?;
        if max_bytes == 0 || max_bytes > MAX_READ_BYTES {
            return Err(Denied);
        }
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{Mode, OFlags, openat2};
            let pinned = openat2(
                &self.root,
                relative,
                OFlags::PATH | OFlags::CLOEXEC,
                Mode::empty(),
                resolution(),
            )
            .map_err(|_| Denied)?;
            let file = reopen_regular(&self.proc_fds, &pinned)?;
            checked_read_prefix(file, max_bytes)
        }
        #[cfg(target_os = "macos")]
        {
            let _ = relative;
            Err(Denied)
        }
    }

    /// Snapshot an existing regular single-link target through the same pinned inode.
    /// This is only an observation for preflight, never permission to write later.
    #[cfg(target_os = "linux")]
    pub(crate) fn edit_snapshot(
        &self,
        relative: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, EditIdentity)> {
        self.edit_snapshot_with(relative, max_bytes, || {})
    }

    #[cfg(target_os = "linux")]
    fn edit_snapshot_with(
        &self,
        relative: &str,
        max_bytes: usize,
        after_stat: impl FnOnce(),
    ) -> Result<(Vec<u8>, EditIdentity)> {
        use rustix::fs::{Mode, OFlags, openat2};
        validate(relative)?;
        if max_bytes > MAX_READ_BYTES {
            return Err(Denied);
        }
        let pinned = openat2(
            &self.root,
            relative,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            resolution(),
        )
        .map_err(|_| Denied)?;
        let file = reopen_regular(&self.proc_fds, &pinned)?;
        let before = EditIdentity::from_fd(&file)?;
        after_stat();
        let bytes = checked_read(file.try_clone().map_err(|_| Denied)?, max_bytes, || {})?;
        let after = EditIdentity::from_fd(&file)?;
        if before != after || bytes.len() as u64 != before.size {
            return Err(Denied);
        }
        Ok((bytes, before))
    }

    /// Open the pinned root for root-relative staging. Writers are restricted to
    /// direct children, so no movable nested parent descriptor can escape the root.
    #[cfg(target_os = "linux")]
    pub(crate) fn edit_directory(&self) -> Result<std::os::fd::OwnedFd> {
        use rustix::fs::{Mode, OFlags, openat2};
        openat2(
            &self.root,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            resolution(),
        )
        .map_err(|_| Denied)
    }

    /// This writer preserves only ordinary Unix permission bits. Reject inherited
    /// special mode bits and any xattrs (including ACL/security labels) rather than
    /// silently dropping metadata when replacing the inode.
    #[cfg(target_os = "linux")]
    pub(crate) fn edit_supported_mode(&self, relative: &str) -> Result<(u32, u32, u32)> {
        use rustix::fs::{Mode, OFlags, flistxattr, openat2};
        let pinned = openat2(
            &self.root,
            relative,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            resolution(),
        )
        .map_err(|_| Denied)?;
        let file = reopen_regular(&self.proc_fds, &pinned)?;
        let stat = regular_stat(&file)?;
        let extended = rustix::fs::statx(
            &file,
            "",
            rustix::fs::AtFlags::EMPTY_PATH | rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
            rustix::fs::StatxFlags::BASIC_STATS,
        )
        .map_err(|_| Denied)?;
        if !extended.stx_attributes.is_empty() {
            return Err(Denied);
        }
        let mode = stat.st_mode as u32;
        if mode & 0o7000 != 0 {
            return Err(Denied);
        }
        let mut attrs = [0u8; 1];
        if flistxattr(&file, &mut attrs[..]).map_err(|_| Denied)? != 0 {
            return Err(Denied);
        }
        Ok((mode & 0o777, stat.st_uid, stat.st_gid))
    }

    /// Enumerate one directory with a hard entry budget (including skipped names).
    /// Empty `relative` denotes the granted root; dot/absolute paths remain invalid.
    /// No symlink, special-file, multi-link-file, non-UTF8 or invalid name is returned.
    /// Results describe an operation-time view, not a stable filesystem snapshot.
    pub fn list(&self, relative: &str, max_entries: usize) -> Result<Vec<Entry>> {
        if !relative.is_empty() {
            validate(relative)?;
        }
        if max_entries == 0 || max_entries > 4096 {
            return Err(Denied);
        }
        #[cfg(target_os = "linux")]
        {
            use rustix::fs::{Dir, FileType, Mode, OFlags, fstat, openat2};
            let fd = openat2(
                &self.root,
                if relative.is_empty() { "." } else { relative },
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
                resolution(),
            )
            .map_err(|_| Denied)?;
            let entries = Dir::new(fd).map_err(|_| Denied)?;
            let mut output = Vec::new();
            let mut seen = 0;
            for entry in entries {
                let entry = entry.map_err(|_| Denied)?;
                let name = entry.file_name().to_bytes();
                if name == b"." || name == b".." {
                    continue;
                }
                seen += 1;
                if seen > max_entries {
                    return Err(Denied);
                }
                let Ok(name) = std::str::from_utf8(name) else {
                    continue;
                };
                if validate(name).is_err() {
                    continue;
                }
                let full = if relative.is_empty() {
                    name.to_owned()
                } else {
                    format!("{relative}/{name}")
                };
                let Ok(pinned) = openat2(
                    &self.root,
                    full.as_str(),
                    OFlags::PATH | OFlags::CLOEXEC,
                    Mode::empty(),
                    resolution(),
                ) else {
                    continue;
                };
                let stat = fstat(&pinned).map_err(|_| Denied)?;
                let directory = match FileType::from_raw_mode(stat.st_mode) {
                    FileType::Directory => true,
                    FileType::RegularFile if stat.st_nlink == 1 => false,
                    _ => continue,
                };
                output.push(Entry {
                    name: name.to_owned(),
                    directory,
                });
            }
            output.sort_unstable_by(|a, b| a.name.cmp(&b.name));
            Ok(output)
        }
        #[cfg(target_os = "macos")]
        {
            Err(Denied)
        }
    }

    /// A prepared name is re-resolved at use, with the same checks as a new request.
    pub fn read_prepared(&self, target: &PreparedTarget<'_>, max_bytes: usize) -> Result<Vec<u8>> {
        if !std::ptr::eq(self, target.workspace) {
            return Err(Denied);
        }
        self.read(&target.relative, max_bytes)
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditIdentity {
    dev: u64,
    ino: u64,
    mount: u64,
    birth_seconds: i64,
    birth_nanos: u32,
    mode: u32,
    size: u64,
    mtime: i64,
    mtime_nsec: u64,
    ctime: i64,
    ctime_nsec: u64,
}

#[cfg(target_os = "linux")]
impl EditIdentity {
    pub(crate) fn permissions(&self) -> u32 {
        self.mode & 0o777
    }

    fn from_fd(fd: &std::os::fd::OwnedFd) -> Result<Self> {
        use rustix::fs::{AtFlags, FileType, StatxFlags, statx};
        let st = regular_stat(fd)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || st.st_nlink != 1 {
            return Err(Denied);
        }
        let size = st.st_size.try_into().map_err(|_| Denied)?;
        let required = StatxFlags::TYPE | StatxFlags::INO | StatxFlags::BTIME | StatxFlags::MNT_ID;
        let birth = statx(
            fd,
            "",
            AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
            required,
        )
        .map_err(|_| Denied)?;
        if !registration::supported_identity(
            birth.stx_mask,
            required.bits(),
            birth.stx_ino,
            birth.stx_mnt_id,
            birth.stx_btime.tv_sec,
            birth.stx_btime.tv_nsec,
        ) || birth.stx_ino != st.st_ino as u64
        {
            return Err(Denied);
        }
        Ok(Self {
            dev: st.st_dev as u64,
            ino: st.st_ino as u64,
            mount: birth.stx_mnt_id,
            birth_seconds: birth.stx_btime.tv_sec,
            birth_nanos: birth.stx_btime.tv_nsec,
            mode: st.st_mode as u32,
            size,
            mtime: st.st_mtime as i64,
            mtime_nsec: st.st_mtime_nsec as u64,
            ctime: st.st_ctime as i64,
            ctime_nsec: st.st_ctime_nsec as u64,
        })
    }
}

fn validate(relative: &str) -> Result<()> {
    // Refuse all percent escapes rather than decoding a second time in another adapter.
    // Colon and backslash are forbidden by this fixed path grammar, rejecting drive-/UNC-like
    // syntax independently of the host OS. UTF-8 names otherwise remain byte-exact.
    if relative.is_empty()
        || relative.len() > 4096
        || relative.starts_with('/')
        || relative
            .bytes()
            .any(|b| b == b'\\' || b == b'%' || b == b':' || b.is_ascii_control())
        || relative
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".." || part.len() > 255)
    {
        return Err(Denied);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn resolution() -> rustix::fs::ResolveFlags {
    use rustix::fs::ResolveFlags;
    ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV
}

#[cfg(target_os = "linux")]
fn regular_size(fd: &std::os::fd::OwnedFd) -> Result<u64> {
    use rustix::fs::FileType;
    regular_stat(fd).and_then(|stat| {
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(Denied);
        }
        stat.st_size.try_into().map_err(|_| Denied)
    })
}

#[cfg(target_os = "linux")]
fn regular_stat(fd: &std::os::fd::OwnedFd) -> Result<rustix::fs::Stat> {
    rustix::fs::fstat(fd).map_err(|_| Denied)
}

#[cfg(target_os = "linux")]
fn require_procfs(proc_fds: &std::os::fd::OwnedFd) -> Result<()> {
    use rustix::fs::{PROC_SUPER_MAGIC, fstatfs};
    if fstatfs(proc_fds).map_err(|_| Denied)?.f_type != PROC_SUPER_MAGIC {
        return Err(Denied);
    }
    Ok(())
}

/// Follow only the kernel's procfs magic link for our still-owned fd, never an
/// untrusted pathname or a procfs directory that has not been type-checked.
#[cfg(target_os = "linux")]
fn reopen_regular(
    proc_fds: &std::os::fd::OwnedFd,
    pinned: &std::os::fd::OwnedFd,
) -> Result<std::os::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags, openat};
    use std::os::fd::AsRawFd;
    require_procfs(proc_fds)?;
    regular_size(pinned)?;
    let file = openat(
        proc_fds,
        pinned.as_raw_fd().to_string(),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Denied)?;
    let before = regular_stat(pinned)?;
    let after = regular_stat(&file)?;
    regular_size(&file)?;
    if (before.st_dev, before.st_ino, before.st_mode) != (after.st_dev, after.st_ino, after.st_mode)
    {
        return Err(Denied);
    }
    Ok(file)
}

#[cfg(target_os = "linux")]
fn checked_read_prefix(fd: std::os::fd::OwnedFd, max_bytes: usize) -> Result<ReadPrefix> {
    use std::io::Read;
    let initial_size = regular_size(&fd)?;
    if max_bytes > MAX_READ_BYTES || initial_size > MAX_READ_BYTES as u64 {
        return Err(Denied);
    }
    let file = std::fs::File::from(fd);
    let mut bytes = Vec::with_capacity(max_bytes.min(initial_size as usize));
    (&file)
        .take(max_bytes as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Denied)?;
    let final_size = file.metadata().map_err(|_| Denied)?.len();
    if final_size > MAX_READ_BYTES as u64 {
        return Err(Denied);
    }
    Ok(ReadPrefix {
        truncated: initial_size > bytes.len() as u64 || final_size > bytes.len() as u64,
        bytes,
    })
}

#[cfg(target_os = "linux")]
fn checked_read(
    fd: std::os::fd::OwnedFd,
    max_bytes: usize,
    after_size_check: impl FnOnce(),
) -> Result<Vec<u8>> {
    use std::io::Read;
    if max_bytes > MAX_READ_BYTES || regular_size(&fd)? > max_bytes as u64 {
        return Err(Denied);
    }
    after_size_check();
    let mut data = Vec::new();
    std::fs::File::from(fd)
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut data)
        .map_err(|_| Denied)?;
    if data.len() > max_bytes {
        return Err(Denied);
    }
    Ok(data)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{fs, io::Write, os::fd::OwnedFd, sync::mpsc, thread};

    #[test]
    fn prefix_read_returns_only_bounded_bytes_and_reports_truncation() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("file"), b"metadata\nSECRET-BODY").unwrap();
        let workspace = Workspace::open(temp.path()).unwrap();
        let prefix = workspace.read_prefix("file", 9).unwrap();
        assert_eq!(prefix.bytes, b"metadata\n");
        assert!(prefix.truncated);
        let complete = workspace.read_prefix("file", 64).unwrap();
        assert_eq!(complete.bytes, b"metadata\nSECRET-BODY");
        assert!(!complete.truncated);
        assert!(workspace.read_prefix("file", 0).is_err());
    }

    #[test]
    fn growth_after_size_check_is_not_a_truncated_success() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, b"123").unwrap();
        let fd: OwnedFd = fs::File::open(&path).unwrap().into();
        let (start, ready) = mpsc::channel();
        let writer = thread::spawn(move || {
            ready.recv().unwrap();
            fs::OpenOptions::new()
                .append(true)
                .open(path)
                .unwrap()
                .write_all(b"4")
                .unwrap();
        });
        assert_eq!(
            checked_read(fd, 3, || {
                start.send(()).unwrap();
                writer.join().unwrap();
            }),
            Err(Denied)
        );
    }

    #[test]
    fn replacement_after_path_pin_cannot_change_reopened_inode() {
        use rustix::fs::{Mode, OFlags, openat2};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, b"safe").unwrap();
        let gate = Workspace::open(temp.path()).unwrap();
        let pinned = openat2(
            &gate.root,
            "file",
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            resolution(),
        )
        .unwrap();
        fs::rename(&path, temp.path().join("moved")).unwrap();
        fs::write(&path, b"replacement").unwrap();
        let fd = reopen_regular(&gate.proc_fds, &pinned).unwrap();
        assert_eq!(checked_read(fd, 10, || {}).unwrap(), b"safe");
        assert_eq!(gate.read("file", 20).unwrap(), b"replacement");
    }

    #[test]
    fn edit_snapshot_rejects_changed_metadata_during_read() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, b"abc").unwrap();
        let gate = Workspace::open(temp.path()).unwrap();
        assert_eq!(
            gate.edit_snapshot_with("file", 512, || {
                fs::write(&path, b"longer").unwrap();
            }),
            Err(Denied)
        );
        assert_eq!(fs::read(&path).unwrap(), b"longer");
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(
            gate.edit_snapshot_with("file", 512, || {
                fs::set_permissions(&path, fs::Permissions::from_mode(mode ^ 0o100)).unwrap();
            }),
            Err(Denied)
        );
        assert_eq!(fs::read(path).unwrap(), b"longer");
    }

    #[test]
    fn arbitrary_fd_directory_cannot_be_used_for_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file");
        fs::write(&path, b"safe").unwrap();
        let fd: OwnedFd = fs::File::open(&path).unwrap().into();
        let fake: OwnedFd = fs::File::open(temp.path()).unwrap().into();
        assert!(reopen_regular(&fake, &fd).is_err());
    }
}
