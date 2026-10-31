//! The Pi extension is embedded beside the adapter that owns Pi argv, then
//! installed from immutable source into Demi's XDG data directory.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

const INDEX: &str = include_str!("../../../../bridge/src/index.ts");
const CLIENT: &str = include_str!("../../../../bridge/src/client.ts");
const PROTOCOL: &str = include_str!("../../../../bridge/src/protocol.ts");
const TOOLS: &str = include_str!("../../../../bridge/src/tools.ts");
const DELIVERY: &str = include_str!("../../../../bridge/src/delivery.ts");
const DIRECTOR_PROMPT: &str = include_str!("../../../../bridge/src/director-prompt.ts");
const REQUESTS: &str = include_str!("../../../../bridge/src/requests.ts");
const ENVIRONMENT: &str = include_str!("../../../../bridge/src/environment.ts");
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Install the bridge and return its entry point. Existing content is verified
/// rather than silently replaced; older content-addressed versions are kept.
pub(super) fn install(data_dir: &Path) -> Result<PathBuf, String> {
    let hash = content_hash();
    let root = data_dir.join("bridge");
    let install_dir = root.join(hash);
    private_dir(data_dir)?;
    private_dir(&root)?;
    private_dir(&install_dir)?;

    write_or_verify(&install_dir, "index.ts", INDEX.as_bytes())?;
    write_or_verify(&install_dir, "client.ts", CLIENT.as_bytes())?;
    write_or_verify(&install_dir, "protocol.ts", PROTOCOL.as_bytes())?;
    write_or_verify(&install_dir, "tools.ts", TOOLS.as_bytes())?;
    write_or_verify(&install_dir, "delivery.ts", DELIVERY.as_bytes())?;
    write_or_verify(
        &install_dir,
        "director-prompt.ts",
        DIRECTOR_PROMPT.as_bytes(),
    )?;
    write_or_verify(&install_dir, "requests.ts", REQUESTS.as_bytes())?;
    write_or_verify(&install_dir, "environment.ts", ENVIRONMENT.as_bytes())?;
    verify_dir(&install_dir)?;

    Ok(install_dir.join("index.ts"))
}

fn content_hash() -> String {
    let mut hash = Sha256::new();
    hash.update(b"demi-bridge-v1\0");
    for (name, contents) in [
        ("index.ts", INDEX.as_bytes()),
        ("client.ts", CLIENT.as_bytes()),
        ("protocol.ts", PROTOCOL.as_bytes()),
        ("tools.ts", TOOLS.as_bytes()),
        ("delivery.ts", DELIVERY.as_bytes()),
        ("director-prompt.ts", DIRECTOR_PROMPT.as_bytes()),
        ("requests.ts", REQUESTS.as_bytes()),
        ("environment.ts", ENVIRONMENT.as_bytes()),
    ] {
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
            verify_contents(&destination, expected)?;
            fs::set_permissions(&destination, fs::Permissions::from_mode(0o600)).map_err(|e| {
                format!(
                    "demi bridge: protect installed file {}: {e}",
                    destination.display()
                )
            })?;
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
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn installs_all_sources_privately_and_idempotently() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data").join("demi");
        let index = install(&data).unwrap();
        let dir = index.parent().unwrap();

        assert!(index.ends_with("index.ts"));
        assert_eq!(fs::read(&index).unwrap(), INDEX.as_bytes());
        assert_eq!(fs::read(dir.join("client.ts")).unwrap(), CLIENT.as_bytes());
        assert_eq!(
            fs::read(dir.join("protocol.ts")).unwrap(),
            PROTOCOL.as_bytes()
        );
        assert_eq!(fs::read(dir.join("tools.ts")).unwrap(), TOOLS.as_bytes());
        assert_eq!(
            fs::read(dir.join("delivery.ts")).unwrap(),
            DELIVERY.as_bytes()
        );
        assert_eq!(
            fs::read(dir.join("director-prompt.ts")).unwrap(),
            DIRECTOR_PROMPT.as_bytes()
        );
        assert_eq!(
            fs::read(dir.join("requests.ts")).unwrap(),
            REQUESTS.as_bytes()
        );
        for private in [&data, &data.join("bridge"), dir] {
            assert_eq!(
                fs::metadata(private).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        for file in [
            "index.ts",
            "client.ts",
            "protocol.ts",
            "tools.ts",
            "delivery.ts",
            "director-prompt.ts",
            "requests.ts",
            "environment.ts",
        ] {
            assert_eq!(
                fs::metadata(dir.join(file)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(
            fs::read_dir(dir).unwrap().count(),
            8,
            "successful atomic writes leave no temporary files"
        );
        let inode = fs::metadata(&index).unwrap().ino();
        assert_eq!(install(&data).unwrap(), index);
        assert_eq!(fs::metadata(&index).unwrap().ino(), inode);
    }

    #[test]
    fn refuses_a_modified_content_addressed_install() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data").join("demi");
        let index = install(&data).unwrap();
        fs::write(&index, "modified extension").unwrap();
        let error = install(&data).unwrap_err();
        assert!(
            error.contains("does not match the embedded source"),
            "{error}"
        );
    }
}
