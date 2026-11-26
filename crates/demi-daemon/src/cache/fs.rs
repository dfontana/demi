//! POSIX descriptor-relative cache filesystem operations.
//!
//! All path components are opened with `O_NOFOLLOW`; pruning stays anchored
//! to the recorded namespace and scope descriptors and never follows a link.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, openat};
use nix::sys::stat::{
    FchmodatFlags, FileStat, Mode, SFlag, fchmod, fchmodat, fstat, fstatat, mkdirat,
};
use nix::unistd::{UnlinkatFlags, unlinkat};

use crate::util::Result;

const DIR_FLAGS: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_DIRECTORY)
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Identity {
    pub device: u64,
    pub inode: u64,
}

impl Identity {
    #[allow(
        clippy::unnecessary_cast,
        reason = "POSIX dev_t and ino_t have different widths across supported Unix targets"
    )]
    pub(crate) fn from_stat(stat: &FileStat) -> Self {
        Self {
            device: stat.st_dev as u64,
            inode: stat.st_ino as u64,
        }
    }
}

/// Resolve existing ancestors while retaining any not-yet-created suffix.
/// This pins the stored path to the resolved XDG directory (not a later
/// retargeting of one of its symlinks).
pub(crate) fn canonical_with_missing(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("current directory: {e}"))?
            .join(path)
    };
    let mut base = absolute.as_path();
    let mut suffix = Vec::new();
    loop {
        match std::fs::canonicalize(base) {
            Ok(mut resolved) => {
                for part in suffix.iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let name = base
                    .file_name()
                    .ok_or_else(|| format!("cannot resolve cache directory {}", path.display()))?;
                suffix.push(name.to_owned());
                base = base
                    .parent()
                    .ok_or_else(|| format!("cannot resolve cache directory {}", path.display()))?;
            }
            Err(error) => {
                return Err(format!(
                    "resolve cache directory {}: {error}",
                    path.display()
                ));
            }
        }
    }
}

/// Open an absolute directory path one component at a time. When requested,
/// missing components are created with 0700. `device` applies only beneath
/// this path's initial directory descriptor, not to unrelated ancestors such
/// as `/` or a separately mounted home directory.
pub(crate) fn open_dir_path(path: &Path, create: bool, device: Option<u64>) -> Result<OwnedFd> {
    if !path.is_absolute() {
        return Err(format!("cache path is not absolute: {}", path.display()));
    }
    let mut fd = openat(nix::fcntl::AT_FDCWD, "/", DIR_FLAGS, Mode::empty())
        .map_err(|e| format!("open / for cache path {}: {e}", path.display()))?;
    let anchor_device = device;
    for component in path.components() {
        let name = match component {
            Component::RootDir => continue,
            Component::Normal(name) => name,
            Component::CurDir => continue,
            Component::ParentDir | Component::Prefix(_) => {
                return Err(format!("non-normal cache path: {}", path.display()));
            }
        };
        let next = match openat(&fd, name, DIR_FLAGS, Mode::empty()) {
            Ok(next) => next,
            Err(Errno::ENOENT) if create => {
                match mkdirat(&fd, name, Mode::from_bits_truncate(0o700)) {
                    Ok(()) | Err(Errno::EEXIST) => {}
                    Err(error) => {
                        return Err(format!(
                            "create cache directory {}: {error}",
                            path.display()
                        ));
                    }
                }
                openat(&fd, name, DIR_FLAGS, Mode::empty())
                    .map_err(|error| format!("open cache directory {}: {error}", path.display()))?
            }
            Err(error) => {
                return Err(format!(
                    "open cache directory {} without following links: {error}",
                    path.display()
                ));
            }
        };
        let stat = fstat(&next).map_err(|e| format!("stat cache directory: {e}"))?;
        check_directory(&stat, &path.display().to_string())?;
        fd = next;
    }
    if let Some(expected) = anchor_device {
        let actual = Identity::from_stat(
            &fstat(&fd).map_err(|e| format!("stat cache path {}: {e}", path.display()))?,
        );
        if actual.device != expected {
            return Err(format!(
                "cache path {} is on another filesystem",
                path.display()
            ));
        }
    }
    Ok(fd)
}

/// Open or create one private child directory relative to an already-open
/// parent. New directories are 0700; an existing entry must be a private,
/// owner-owned directory on the parent's device.
pub(crate) fn open_private_child(
    parent: &impl AsFd,
    name: &OsStr,
    parent_device: u64,
    create: bool,
) -> Result<OwnedFd> {
    let child = match openat(parent, name, DIR_FLAGS, Mode::empty()) {
        Ok(child) => child,
        Err(Errno::ENOENT) if create => {
            match mkdirat(parent, name, Mode::from_bits_truncate(0o700)) {
                Ok(()) | Err(Errno::EEXIST) => {}
                Err(error) => return Err(format!("create cache directory {:?}: {error}", name)),
            }
            openat(parent, name, DIR_FLAGS, Mode::empty())
                .map_err(|error| format!("open cache directory {:?}: {error}", name))?
        }
        Err(error) => {
            return Err(format!(
                "open cache directory {:?} without following links: {error}",
                name
            ));
        }
    };
    let stat = fstat(&child).map_err(|e| format!("stat cache directory: {e}"))?;
    check_private_directory(&stat, &format!("cache directory {:?}", name))?;
    let identity = Identity::from_stat(&stat);
    if identity.device != parent_device {
        return Err(format!(
            "cache directory {:?} is on another filesystem",
            name
        ));
    }
    Ok(child)
}

pub(crate) fn verify_private(fd: &impl AsFd, label: &str) -> Result<()> {
    let stat = fstat(fd).map_err(|e| format!("stat {label}: {e}"))?;
    check_private_directory(&stat, label)
}

/// The pre-existing XDG app cache root may have mode 0755 from older Demi
/// builds. It remains safe if owned by this user and not group/world-writable;
/// do not chmod or otherwise broaden/narrow it during cache placement.
pub(crate) fn verify_cache_base(fd: &impl AsFd, label: &str) -> Result<()> {
    let stat = fstat(fd).map_err(|e| format!("stat {label}: {e}"))?;
    check_directory(&stat, label)?;
    if stat.st_uid != nix::unistd::getuid().as_raw() {
        return Err(format!("{label} is not owned by this user"));
    }
    if stat.st_mode & 0o022 != 0 {
        return Err(format!("{label} is group/world-writable"));
    }
    Ok(())
}

pub(crate) fn entry_identity(parent: &impl AsFd, name: &OsStr) -> Result<Option<(Identity, bool)>> {
    match fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some((
            Identity::from_stat(&stat),
            SFlag::from_bits_truncate(stat.st_mode) == SFlag::S_IFDIR,
        ))),
        Err(Errno::ENOENT) => Ok(None),
        Err(error) => Err(format!("stat cache entry {:?}: {error}", name)),
    }
}

pub(crate) fn identity(fd: &impl AsFd) -> Result<Identity> {
    fstat(fd)
        .map(|stat| Identity::from_stat(&stat))
        .map_err(|e| format!("stat cache directory: {e}"))
}

pub(crate) fn verify_directory(fd: &impl AsFd, expected: Identity, label: &str) -> Result<()> {
    let stat = fstat(fd).map_err(|e| format!("stat {label}: {e}"))?;
    check_directory(&stat, label)?;
    let actual = Identity::from_stat(&stat);
    if actual != expected {
        return Err(format!("{label} identity changed"));
    }
    Ok(())
}

fn check_directory(stat: &FileStat, label: &str) -> Result<()> {
    if SFlag::from_bits_truncate(stat.st_mode) != SFlag::S_IFDIR {
        return Err(format!("{label} is not a directory"));
    }
    Ok(())
}

fn check_private_directory(stat: &FileStat, label: &str) -> Result<()> {
    check_directory(stat, label)?;
    if stat.st_uid != nix::unistd::getuid().as_raw() {
        return Err(format!("{label} is not owned by this user"));
    }
    if stat.st_mode & 0o077 != 0 {
        return Err(format!("{label} is not private (expected mode 0700)"));
    }
    Ok(())
}

pub(crate) fn create_leaf(
    parent: &impl AsFd,
    name: &OsStr,
    device: u64,
) -> Result<(OwnedFd, Identity)> {
    mkdirat(parent, name, Mode::from_bits_truncate(0o700))
        .map_err(|e| format!("create cache scope {:?}: {e}", name))?;
    let fd = openat(parent, name, DIR_FLAGS, Mode::empty())
        .map_err(|e| format!("open new cache scope {:?}: {e}", name))?;
    let stat = fstat(&fd).map_err(|e| format!("stat new cache scope: {e}"))?;
    check_private_directory(&stat, &format!("cache scope {:?}", name))?;
    let identity = Identity::from_stat(&stat);
    if identity.device != device {
        return Err(format!("cache scope {:?} is on another filesystem", name));
    }
    Ok((fd, identity))
}

pub(crate) fn open_leaf(
    parent: &impl AsFd,
    name: &OsStr,
    device: u64,
    expected: Identity,
    label: &str,
) -> Result<OwnedFd> {
    let fd = openat(parent, name, DIR_FLAGS, Mode::empty())
        .map_err(|e| format!("open {label} without following links: {e}"))?;
    verify_directory(&fd, expected, label)?;
    verify_private(&fd, label)?;
    if expected.device != device {
        return Err(format!("{label} is on another filesystem"));
    }
    Ok(fd)
}

/// Estimate allocated disk blocks without following symlinks. File hardlinks
/// are unlinked safely and counted once per scope, so this is an approximation.
/// Bind-mounted directories, cross-device entries and unreadable entries fail
/// closed rather than producing a misleading size.
pub(crate) fn allocated_bytes(root: OwnedFd, root_device: u64) -> Result<u64> {
    let root_stat = fstat(&root).map_err(|e| format!("stat cache scope: {e}"))?;
    let root_id = Identity::from_stat(&root_stat);
    if root_id.device != root_device {
        return Err("cache scope is on another filesystem".into());
    }
    let mut seen_dirs = HashSet::from([root_id]);
    let mut seen_objects = HashSet::from([root_id]);
    let mut total = allocated(&root_stat);
    scan_dir(
        root,
        root_device,
        &mut seen_dirs,
        &mut seen_objects,
        &mut total,
    )?;
    Ok(total)
}

fn allocated(stat: &FileStat) -> u64 {
    (stat.st_blocks.max(0) as u64).saturating_mul(512)
}

fn scan_dir(
    fd: OwnedFd,
    root_device: u64,
    seen_dirs: &mut HashSet<Identity>,
    seen_objects: &mut HashSet<Identity>,
    total: &mut u64,
) -> Result<()> {
    let mut dir = Dir::from_fd(fd).map_err(|e| format!("read cache directory: {e}"))?;
    let entries = dir
        .iter()
        .map(|entry| {
            entry
                .map(|entry| entry.file_name().to_owned())
                .map_err(|e| format!("read cache directory entry: {e}"))
        })
        .collect::<Result<Vec<_>>>()?;
    for name in entries {
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        let stat = fstatat(&dir, name.as_c_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
            .map_err(|e| format!("stat cache entry {:?}: {e}", name))?;
        let id = Identity::from_stat(&stat);
        if id.device != root_device {
            return Err(format!(
                "cache entry {:?} crosses a filesystem boundary",
                name
            ));
        }
        let kind = SFlag::from_bits_truncate(stat.st_mode);
        if seen_objects.insert(id) {
            *total = total.saturating_add(allocated(&stat));
        }
        if kind == SFlag::S_IFDIR {
            if !seen_dirs.insert(id) {
                return Err(format!("cache directory alias at {:?}", name));
            }
            let child = openat(&dir, name.as_c_str(), DIR_FLAGS, Mode::empty()).map_err(|e| {
                format!(
                    "open cache directory {:?} without following links: {e}",
                    name
                )
            })?;
            if Identity::from_stat(
                &fstat(&child).map_err(|e| format!("stat cache directory: {e}"))?,
            ) != id
            {
                return Err(format!(
                    "cache directory {:?} changed during inventory",
                    name
                ));
            }
            scan_dir(child, root_device, seen_dirs, seen_objects, total)?;
        }
    }
    Ok(())
}

/// Remove only the recorded scope inode, recursively using `*at` operations.
/// Symlinks are unlinked as links; directories are opened no-follow and must
/// remain on the root device. Only cache-owned directories gain owner rwx;
/// no file, namespace root or parent is chmod'ed.
pub(crate) fn remove_leaf(
    parent: &impl AsFd,
    name: &OsStr,
    expected: Identity,
    root_device: u64,
    generation: &str,
) -> Result<()> {
    let stat = match fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::ENOENT) => return Ok(()),
        Err(error) => return Err(format!("stat cache scope {:?}: {error}", name)),
    };
    let current = Identity::from_stat(&stat);
    if current != expected || current.device != root_device {
        return Err(format!("cache scope {:?} identity changed", name));
    }
    if SFlag::from_bits_truncate(stat.st_mode) != SFlag::S_IFDIR {
        return Err(format!("cache scope {:?} is not a directory", name));
    }
    if stat.st_uid != nix::unistd::getuid().as_raw() || stat.st_mode & 0o077 != 0 {
        return Err(format!(
            "cache scope {:?} is not a private owned directory",
            name
        ));
    }
    let fd = openat(parent, name, DIR_FLAGS, Mode::empty())
        .map_err(|e| format!("open cache scope {:?} without following links: {e}", name))?;
    verify_directory(&fd, expected, "cache scope")?;
    super::witness::verify(&fd, generation)?;
    let mut seen_dirs = HashSet::from([expected]);
    let leaf = clear_dir(fd, root_device, &mut seen_dirs, true)?;
    let final_stat = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)
        .map_err(|e| format!("recheck cache scope {:?}: {e}", name))?;
    if Identity::from_stat(&final_stat) != expected
        || SFlag::from_bits_truncate(final_stat.st_mode) != SFlag::S_IFDIR
    {
        return Err(format!(
            "cache scope {:?} identity changed before removal",
            name
        ));
    }
    // Keep the witness through any partial clear; an interruption before
    // the final rmdir leaves an unproved directory and fails closed.
    super::witness::remove(&leaf, generation)?;
    unlinkat(parent, name, UnlinkatFlags::RemoveDir)
        .map_err(|e| format!("remove cache scope {:?}: {e}", name))?;
    Ok(())
}

fn clear_dir(
    fd: OwnedFd,
    root_device: u64,
    seen_dirs: &mut HashSet<Identity>,
    keep_witness: bool,
) -> Result<Dir> {
    make_owner_writable(&fd, "cache directory")?;
    let mut dir = Dir::from_fd(fd).map_err(|e| format!("read cache directory: {e}"))?;
    let entries = dir
        .iter()
        .map(|entry| {
            entry
                .map(|entry| entry.file_name().to_owned())
                .map_err(|e| format!("read cache directory entry: {e}"))
        })
        .collect::<Result<Vec<_>>>()?;
    for name in entries {
        if name.to_bytes() == b"."
            || name.to_bytes() == b".."
            || keep_witness && name.to_bytes() == super::witness::NAME.as_bytes()
        {
            continue;
        }
        let stat = fstatat(&dir, name.as_c_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
            .map_err(|e| format!("stat cache entry {:?}: {e}", name))?;
        let id = Identity::from_stat(&stat);
        if id.device != root_device {
            return Err(format!(
                "cache entry {:?} crosses a filesystem boundary",
                name
            ));
        }
        let kind = SFlag::from_bits_truncate(stat.st_mode);
        if kind == SFlag::S_IFDIR {
            if !seen_dirs.insert(id) {
                return Err(format!("cache directory alias at {:?}", name));
            }
            make_child_owner_writable(&dir, OsStr::from_bytes(name.as_bytes()), &stat)?;
            let child = openat(&dir, name.as_c_str(), DIR_FLAGS, Mode::empty()).map_err(|e| {
                format!(
                    "open cache directory {:?} without following links: {e}",
                    name
                )
            })?;
            if Identity::from_stat(
                &fstat(&child).map_err(|e| format!("stat cache directory: {e}"))?,
            ) != id
            {
                return Err(format!("cache directory {:?} changed during pruning", name));
            }
            clear_dir(child, root_device, seen_dirs, false)?;
            let current = fstatat(&dir, name.as_c_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
                .map_err(|e| format!("recheck cache directory {:?}: {e}", name))?;
            if Identity::from_stat(&current) != id {
                return Err(format!("cache directory {:?} identity changed", name));
            }
            unlinkat(&dir, name.as_c_str(), UnlinkatFlags::RemoveDir)
                .map_err(|e| format!("remove cache directory {:?}: {e}", name))?;
        } else {
            let current = fstatat(&dir, name.as_c_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
                .map_err(|e| format!("recheck cache entry {:?}: {e}", name))?;
            if Identity::from_stat(&current) != id || current.st_mode != stat.st_mode {
                return Err(format!("cache entry {:?} identity changed", name));
            }
            unlinkat(&dir, name.as_c_str(), UnlinkatFlags::NoRemoveDir)
                .map_err(|e| format!("remove cache entry {:?}: {e}", name))?;
        }
    }
    Ok(dir)
}

fn make_owner_writable(fd: &impl AsFd, label: &str) -> Result<()> {
    let stat = fstat(fd).map_err(|e| format!("stat {label}: {e}"))?;
    check_directory(&stat, label)?;
    if stat.st_mode & 0o700 != 0o700 {
        fchmod(fd, Mode::from_bits_truncate(stat.st_mode | 0o700))
            .map_err(|e| format!("make {label} owner-writable: {e}"))?;
    }
    Ok(())
}

/// Add owner rwx to a child directory that is not searchable enough to open.
/// The operation is descriptor-relative and explicitly does not follow links.
fn make_child_owner_writable(parent: &impl AsFd, name: &OsStr, stat: &FileStat) -> Result<()> {
    if stat.st_mode & 0o700 == 0o700 {
        return Ok(());
    }
    fchmodat(
        parent,
        name,
        Mode::from_bits_truncate(stat.st_mode | 0o700),
        FchmodatFlags::NoFollowSymlink,
    )
    .map_err(|e| format!("make cache directory {:?} owner-writable: {e}", name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    const GEN: &str = "TEST-CACHE-GENERATION";

    fn create(path: &Path, mode: u32) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn descriptor_relative_prune_does_not_follow_symlink_or_change_outer_modes() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = std::fs::canonicalize(temp.path()).unwrap();
        let base = temp_root.join("cache");
        let namespace = base.join("scopes/v1/workspace");
        create(&namespace, 0o700);
        let leaf = namespace.join("WS1");
        create(&leaf, 0o700);
        let readonly = leaf.join("readonly");
        create(&readonly, 0o700);
        std::fs::write(readonly.join("file"), b"cache").unwrap();
        std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o555)).unwrap();
        let outside = temp_root.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep"), b"precious").unwrap();
        symlink(&outside, leaf.join("link")).unwrap();

        let base_path = canonical_with_missing(&base).unwrap();
        let base_fd = open_dir_path(&base_path, false, None).unwrap();
        let base_id = identity(&base_fd).unwrap();
        let parent_path = namespace.canonicalize().unwrap();
        let parent = open_dir_path(&parent_path, false, Some(base_id.device)).unwrap();
        let leaf_fd = open_leaf(
            &parent,
            OsStr::new("WS1"),
            base_id.device,
            identity(&open_dir_path(&leaf, false, Some(base_id.device)).unwrap()).unwrap(),
            "test cache scope",
        )
        .unwrap();
        let leaf_id = identity(&leaf_fd).unwrap();
        crate::cache::witness::create(&leaf_fd, GEN).unwrap();
        drop(leaf_fd);

        remove_leaf(&parent, OsStr::new("WS1"), leaf_id, base_id.device, GEN).unwrap();
        assert!(!leaf.exists());
        assert_eq!(std::fs::read(outside.join("keep")).unwrap(), b"precious");
        assert_eq!(
            std::fs::metadata(&namespace).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn leaf_identity_substitution_is_refused_then_original_inode_can_be_restored() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = std::fs::canonicalize(temp.path()).unwrap();
        let root = temp_root.join("root");
        create(&root, 0o700);
        let scope = root.join("scope");
        create(&scope, 0o700);
        std::fs::write(scope.join("payload"), b"one").unwrap();
        let root_fd = open_dir_path(&root, false, None).unwrap();
        let root_id = identity(&root_fd).unwrap();
        let original_fd = open_dir_path(&scope, false, Some(root_id.device)).unwrap();
        let original = identity(&original_fd).unwrap();
        crate::cache::witness::create(&original_fd, GEN).unwrap();
        drop(original_fd);

        let moved = root.join("original");
        std::fs::rename(&scope, &moved).unwrap();
        create(&scope, 0o700);
        assert!(remove_leaf(&root_fd, OsStr::new("scope"), original, root_id.device, GEN).is_err());
        std::fs::remove_dir(&scope).unwrap();
        std::fs::rename(&moved, &scope).unwrap();
        remove_leaf(&root_fd, OsStr::new("scope"), original, root_id.device, GEN).unwrap();
        assert!(!scope.exists());
    }

    #[test]
    fn inventory_deduplicates_hardlinks_and_prune_unlinks_only_the_cache_name() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = std::fs::canonicalize(temp.path()).unwrap();
        let root = temp_root.join("root");
        let leaf = root.join("scope");
        create(&leaf, 0o700);
        let file = leaf.join("payload");
        std::fs::write(&file, b"linked").unwrap();
        std::fs::hard_link(&file, temp_root.join("outside-link")).unwrap();
        let root_fd = open_dir_path(&root, false, None).unwrap();
        let root_id = identity(&root_fd).unwrap();
        let leaf_fd = open_dir_path(&leaf, false, Some(root_id.device)).unwrap();
        let leaf_id = identity(&leaf_fd).unwrap();
        crate::cache::witness::create(&leaf_fd, GEN).unwrap();
        assert!(allocated_bytes(leaf_fd, root_id.device).unwrap() > 0);
        remove_leaf(&root_fd, OsStr::new("scope"), leaf_id, root_id.device, GEN).unwrap();
        assert!(!file.exists());
        assert_eq!(
            std::fs::read(temp_root.join("outside-link")).unwrap(),
            b"linked"
        );
    }

    #[test]
    fn an_external_symlink_at_the_scope_root_is_not_opened_or_removed() {
        let temp = tempfile::tempdir().unwrap();
        let temp_root = std::fs::canonicalize(temp.path()).unwrap();
        let root = temp_root.join("root");
        create(&root, 0o700);
        let outside = temp_root.join("outside");
        create(&outside, 0o700);
        std::fs::write(outside.join("keep"), b"safe").unwrap();
        symlink(&outside, root.join("scope")).unwrap();
        let root_fd = open_dir_path(&root, false, None).unwrap();
        let root_id = identity(&root_fd).unwrap();
        let symlink_stat =
            fstatat(&root_fd, OsStr::new("scope"), AtFlags::AT_SYMLINK_NOFOLLOW).unwrap();
        assert!(
            remove_leaf(
                &root_fd,
                OsStr::new("scope"),
                Identity::from_stat(&symlink_stat),
                root_id.device,
                GEN,
            )
            .is_err()
        );
        assert!(outside.join("keep").exists());
        assert!(
            std::fs::symlink_metadata(root.join("scope"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}
