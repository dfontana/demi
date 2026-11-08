//! The Pi extension is embedded beside the adapter that owns Pi argv, then
//! installed from immutable source into Demi's XDG data directory.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

const ENTRY_POINT: &str = "index.ts";
// One manifest for hashing, installation, verification and tests. Preserve this
// order: it is part of the v1 content hash and existing installation paths.
const SOURCES: &[(&str, &[u8])] = &[
    (
        ENTRY_POINT,
        include_bytes!("../../../../bridge/src/index.ts"),
    ),
    (
        "client.ts",
        include_bytes!("../../../../bridge/src/client.ts"),
    ),
    (
        "protocol.ts",
        include_bytes!("../../../../bridge/src/protocol.ts"),
    ),
    (
        "tools.ts",
        include_bytes!("../../../../bridge/src/tools.ts"),
    ),
    (
        "delivery.ts",
        include_bytes!("../../../../bridge/src/delivery.ts"),
    ),
    (
        "director-prompt.ts",
        include_bytes!("../../../../bridge/src/director-prompt.ts"),
    ),
    (
        "requests.ts",
        include_bytes!("../../../../bridge/src/requests.ts"),
    ),
    (
        "environment.ts",
        include_bytes!("../../../../bridge/src/environment.ts"),
    ),
    (
        "acked-push.ts",
        include_bytes!("../../../../bridge/src/acked-push.ts"),
    ),
    ("util.ts", include_bytes!("../../../../bridge/src/util.ts")),
];
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Install the bridge and return its entry point. Existing files must already
/// be regular, byte-identical and 0600: refuse mismatches without replacing or
/// chmodding them. Directories are tightened to 0700; older content-addressed
/// versions are kept.
pub(super) fn install(data_dir: &Path) -> Result<PathBuf, String> {
    let hash = content_hash();
    let root = data_dir.join("bridge");
    let install_dir = root.join(hash);
    private_dir(data_dir)?;
    private_dir(&root)?;
    private_dir(&install_dir)?;

    for &(name, contents) in SOURCES {
        write_or_verify(&install_dir, name, contents)?;
    }
    verify_dir(&install_dir)?;

    Ok(install_dir.join(ENTRY_POINT))
}

fn content_hash() -> String {
    let mut hash = Sha256::new();
    hash.update(b"demi-bridge-v1\0");
    for &(name, contents) in SOURCES {
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update((contents.len() as u64).to_be_bytes());
        hash.update(contents);
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path)
        .map_err(|e| format!("demi bridge: create directory {}: {e}", path.display()))?;
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("demi bridge: inspect directory {}: {e}", path.display()))?;
    if !meta.file_type().is_dir() {
        return Err(format!(
            "demi bridge: {} is not a directory",
            path.display()
        ));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("demi bridge: protect directory {}: {e}", path.display()))
}

fn verify_dir(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("demi bridge: verify directory {}: {e}", path.display()))?;
    if !meta.file_type().is_dir() || meta.permissions().mode() & 0o777 != 0o700 {
        return Err(format!(
            "demi bridge: installed directory {} is not a private 0700 directory",
            path.display()
        ));
    }
    Ok(())
}

fn write_or_verify(dir: &Path, name: &str, expected: &[u8]) -> Result<(), String> {
    let destination = dir.join(name);
    match fs::symlink_metadata(&destination) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(format!(
                    "demi bridge: installed {} is not a regular file",
                    destination.display()
                ));
            }
            verify_contents(&destination, expected)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            atomic_write(dir, &destination, name, expected)?;
            verify_contents(&destination, expected)
        }
        Err(e) => Err(format!(
            "demi bridge: inspect installed file {}: {e}",
            destination.display()
        )),
    }
}

fn atomic_write(dir: &Path, destination: &Path, name: &str, contents: &[u8]) -> Result<(), String> {
    let temp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let write_result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|e| format!("create temporary bridge file {}: {e}", temp.display()))?;
        file.write_all(contents)
            .map_err(|e| format!("write temporary bridge file {}: {e}", temp.display()))?;
        file.sync_all()
            .map_err(|e| format!("flush temporary bridge file {}: {e}", temp.display()))?;
        drop(file);
        fs::rename(&temp, destination)
            .map_err(|e| format!("install bridge file {}: {e}", destination.display()))?;
        Ok::<_, String>(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result
}

fn verify_contents(path: &Path, expected: &[u8]) -> Result<(), String> {
    let contents = fs::read(path)
        .map_err(|e| format!("demi bridge: verify installed file {}: {e}", path.display()))?;
    if contents != expected {
        return Err(format!(
            "demi bridge: installed file {} does not match the embedded source",
            path.display()
        ));
    }
    let meta = fs::symlink_metadata(path).map_err(|e| {
        format!(
            "demi bridge: inspect installed file {}: {e}",
            path.display()
        )
    })?;
    if !meta.file_type().is_file() || meta.permissions().mode() & 0o777 != 0o600 {
        return Err(format!(
            "demi bridge: installed file {} is not a private 0600 file",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::os::unix::fs::{MetadataExt, symlink};

    #[test]
    fn manifest_covers_every_bridge_source() {
        let sources_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bridge/src");
        let source_names: BTreeSet<_> = fs::read_dir(sources_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let embedded_names: BTreeSet<_> = SOURCES
            .iter()
            .map(|(name, _)| std::ffi::OsString::from(name))
            .collect();
        assert_eq!(embedded_names.len(), SOURCES.len(), "unique source names");
        assert_eq!(source_names, embedded_names);
    }

    #[test]
    fn installs_all_sources_privately_and_idempotently() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data").join("demi");
        let index = install(&data).unwrap();
        let dir = index.parent().unwrap();

        assert_eq!(
            index,
            data.join("bridge").join(content_hash()).join(ENTRY_POINT)
        );
        for private in [&data, &data.join("bridge"), dir] {
            assert_eq!(
                fs::metadata(private).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let mut inodes = Vec::new();
        for &(name, contents) in SOURCES {
            let path = dir.join(name);
            assert_eq!(fs::read(&path).unwrap(), contents, "{name}");
            let meta = fs::metadata(&path).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600, "{name}");
            inodes.push((path, meta.ino()));
        }
        assert_eq!(
            fs::read_dir(dir).unwrap().count(),
            SOURCES.len(),
            "successful atomic writes leave no temporary files"
        );
        assert_eq!(install(&data).unwrap(), index);
        for (path, inode) in inodes {
            assert_eq!(fs::metadata(&path).unwrap().ino(), inode, "{path:?}");
        }
    }

    #[test]
    fn refuses_a_modified_content_addressed_install() {
        for &(name, _) in SOURCES {
            let temp = tempfile::tempdir().unwrap();
            let data = temp.path().join("data").join("demi");
            let index = install(&data).unwrap();
            let path = index.parent().unwrap().join(name);
            fs::write(&path, "modified extension").unwrap();
            let error = install(&data).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(
                error.contains("does not match the embedded source"),
                "{error}"
            );
            assert_eq!(fs::read(&path).unwrap(), b"modified extension");
        }
    }

    #[test]
    fn refuses_incorrect_file_permissions_without_repair() {
        for &(name, contents) in SOURCES {
            let temp = tempfile::tempdir().unwrap();
            let data = temp.path().join("data").join("demi");
            let index = install(&data).unwrap();
            let path = index.parent().unwrap().join(name);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            let inode = fs::metadata(&path).unwrap().ino();

            let error = install(&data).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(error.contains("is not a private 0600 file"), "{error}");
            let meta = fs::metadata(&path).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o644);
            assert_eq!(meta.ino(), inode);
            assert_eq!(fs::read(&path).unwrap(), contents);
        }
    }

    #[test]
    fn refuses_non_regular_sources_without_replacing_them() {
        for &(name, contents) in SOURCES {
            for as_symlink in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let data = temp.path().join("data").join("demi");
                let index = install(&data).unwrap();
                let path = index.parent().unwrap().join(name);
                fs::remove_file(&path).unwrap();
                let target = temp.path().join("outside.ts");
                if as_symlink {
                    fs::write(&target, contents).unwrap();
                    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
                    symlink(&target, &path).unwrap();
                } else {
                    fs::create_dir(&path).unwrap();
                }

                let error = install(&data).unwrap_err();
                assert!(error.contains(&path.display().to_string()), "{error}");
                assert!(error.contains("is not a regular file"), "{error}");
                let file_type = fs::symlink_metadata(&path).unwrap().file_type();
                if as_symlink {
                    assert!(file_type.is_symlink());
                    assert_eq!(fs::read_link(&path).unwrap(), target);
                    assert_eq!(fs::read(&target).unwrap(), contents);
                    assert_eq!(
                        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                        0o644
                    );
                } else {
                    assert!(file_type.is_dir());
                }
            }
        }
    }

    #[test]
    fn restores_missing_sources_and_keeps_older_installs() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data").join("demi");
        let index = install(&data).unwrap();
        let dir = index.parent().unwrap();
        let older = data.join("bridge").join("older-content-hash");
        fs::create_dir(&older).unwrap();
        let older_source = older.join(ENTRY_POINT);
        fs::write(&older_source, "older extension").unwrap();

        for &(name, contents) in SOURCES {
            let path = dir.join(name);
            fs::remove_file(&path).unwrap();
            assert_eq!(install(&data).unwrap(), index);
            assert_eq!(fs::read(&path).unwrap(), contents);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(fs::read(&older_source).unwrap(), b"older extension");
        assert_eq!(fs::read_dir(dir).unwrap().count(), SOURCES.len());
    }

    #[test]
    fn tightens_directory_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data").join("demi");
        let index = install(&data).unwrap();
        let directories = [&data, &data.join("bridge"), index.parent().unwrap()];
        for path in directories {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(install(&data).unwrap(), index);
        for path in directories {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }
}
