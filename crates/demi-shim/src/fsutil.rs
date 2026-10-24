use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::Path;

use nix::unistd;

use crate::{Res, err};

/// Creates `p` as 0700 if missing, then requires it to be a real directory
/// owned by us with no group/world access.
pub(crate) fn private_dir(p: &Path) -> Res<()> {
    if let Err(e) = DirBuilder::new().mode(0o700).create(p)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(format!("mkdir {}: {e}", p.display()));
    }
    let m = fs::symlink_metadata(p).map_err(err("stat runtime dir"))?;
    if !m.is_dir() || m.uid() != unistd::getuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(format!(
            "{} must be a 0700 directory owned by us",
            p.display()
        ));
    }
    Ok(())
}
