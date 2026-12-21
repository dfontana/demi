//! An exclusive per-creation witness distinguishes a cache from an ordinary
//! replacement even when the filesystem recycles the original directory inode.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsFd;

use nix::fcntl::{OFlag, openat};
use nix::sys::stat::{Mode, SFlag, fstat};
use nix::unistd::{UnlinkatFlags, unlinkat};

use crate::util::{Result, ctx};

pub(crate) const NAME: &str = ".demi-cache-generation";

pub(crate) fn create(dir: &impl AsFd, generation: &str) -> Result<()> {
    let fd = openat(
        dir,
        NAME,
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::S_IRUSR | Mode::S_IWUSR,
    )
    .map_err(ctx("create cache ownership witness"))?;
    let mut file = File::from(fd);
    file.write_all(generation.as_bytes())
        .map_err(ctx("write cache ownership witness"))?;
    file.sync_all().map_err(ctx("sync cache ownership witness"))
}

pub(crate) fn verify(dir: &impl AsFd, generation: &str) -> Result<()> {
    let fd = openat(
        dir,
        NAME,
        OFlag::O_RDONLY | OFlag::O_NONBLOCK | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    )
    .map_err(ctx("missing or inaccessible cache ownership witness"))?;
    let stat = fstat(&fd).map_err(ctx("stat cache ownership witness"))?;
    if SFlag::from_bits_truncate(stat.st_mode) != SFlag::S_IFREG
        || stat.st_nlink != 1
        || stat.st_uid != nix::unistd::getuid().as_raw()
        || stat.st_mode & 0o077 != 0
        || u64::try_from(stat.st_size).ok() != Some(generation.len() as u64)
    {
        return Err("cache ownership witness has changed".into());
    }
    let mut actual = Vec::with_capacity(generation.len());
    File::from(fd)
        .take(generation.len() as u64 + 1)
        .read_to_end(&mut actual)
        .map_err(ctx("read cache ownership witness"))?;
    if actual != generation.as_bytes() {
        return Err("cache ownership witness has changed".into());
    }
    Ok(())
}

pub(crate) fn remove(dir: &impl AsFd, generation: &str) -> Result<()> {
    verify(dir, generation)?;
    unlinkat(dir, NAME, UnlinkatFlags::NoRemoveDir).map_err(ctx("unlink cache ownership witness"))
}
