//! Pi's agent directory (`PI_CODING_AGENT_DIR`, DESIGN §10): the root of the
//! global MCP catalog and the directory passed to every Pi launch.

use std::path::PathBuf;

use etcetera::base_strategy::{BaseStrategy, Xdg};

/// Pi's agent directory, resolved like Pi 1.4's `getAgentDir()`.
pub fn agent_dir_from_env() -> Result<PathBuf, String> {
    let home = || {
        Xdg::new()
            .map(|xdg| xdg.home_dir().to_owned())
            .map_err(|error| format!("Pi agent directory: {error}"))
    };
    let cwd = || std::env::current_dir().map_err(|error| format!("Pi agent directory: {error}"));
    resolve_agent_dir(std::env::var_os("PI_CODING_AGENT_DIR"), home, cwd)
}

/// Pi 1.4 (`config.js` `getAgentDir` → `utils/paths.js` `normalizePath`):
/// an unset or empty `PI_CODING_AGENT_DIR` means `~/.pi/agent`; exactly `~`
/// is HOME and a leading `~/` is joined to HOME (`~user` is not expanded);
/// a `file://` URL becomes its path; anything else is used as given. Pi
/// resolves a remaining relative path against its own process cwd. Demi
/// anchors it once to the daemon's cwd and passes the absolute result to
/// every launch, so the MCP catalog and the child Pi share a root.
fn resolve_agent_dir(
    value: Option<std::ffi::OsString>,
    home: impl FnOnce() -> Result<PathBuf, String>,
    cwd: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(home()?.join(".pi/agent"));
    };
    let bytes = value.as_bytes();
    let path = if bytes == b"~" {
        home()?
    } else if let Some(rest) = bytes.strip_prefix(b"~/") {
        home()?.join(std::ffi::OsStr::from_bytes(rest))
    } else if let Some(url) = bytes.strip_prefix(b"file://") {
        PathBuf::from(std::ffi::OsString::from_vec(
            file_url_path(url).ok_or_else(|| {
                format!(
                    "Pi agent directory: unsupported file URL in PI_CODING_AGENT_DIR: {}",
                    value.to_string_lossy()
                )
            })?,
        ))
    } else {
        PathBuf::from(value)
    };
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(cwd()?.join(path))
    }
}

/// The path of a local `file://` URL (after the scheme), percent-decoded as
/// Node's `fileURLToPath` does on POSIX: the host must be empty or
/// `localhost`, and an encoded `/` is refused.
fn file_url_path(rest: &[u8]) -> Option<Vec<u8>> {
    let path = rest
        .strip_prefix(b"localhost")
        .filter(|path| path.starts_with(b"/"))
        .unwrap_or(rest);
    if !path.starts_with(b"/") {
        return None;
    }
    let path = path
        .split(|byte| *byte == b'?' || *byte == b'#')
        .next()
        .unwrap_or_default();
    let mut decoded = Vec::with_capacity(path.len());
    let mut index = 0;
    while index < path.len() {
        if path[index] == b'%' {
            let hex = std::str::from_utf8(path.get(index + 1..index + 3)?).ok()?;
            let byte = u8::from_str_radix(hex, 16).ok()?;
            if byte == b'/' {
                return None;
            }
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(path[index]);
            index += 1;
        }
    }
    Some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_dir_follows_pi_get_agent_dir() {
        let home = PathBuf::from("/tmp/demi-test-home");
        let cwd = PathBuf::from("/tmp/demi-test-cwd");
        let resolve = |value: Option<&str>| {
            resolve_agent_dir(
                value.map(std::ffi::OsString::from),
                || Ok(home.clone()),
                || Ok(cwd.clone()),
            )
            .unwrap()
        };
        assert_eq!(resolve(None), home.join(".pi/agent"));
        assert_eq!(resolve(Some("")), home.join(".pi/agent"), "empty is unset");
        assert_eq!(resolve(Some("~")), home);
        assert_eq!(resolve(Some("~/custom")), home.join("custom"));
        assert_eq!(resolve(Some("/abs/agent")), PathBuf::from("/abs/agent"));
        assert_eq!(resolve(Some("rel/agent")), cwd.join("rel/agent"));
        assert_eq!(
            resolve(Some("~other/agent")),
            cwd.join("~other/agent"),
            "Pi does not expand ~user"
        );
        assert_eq!(
            resolve(Some("file:///abs/my%20agent")),
            PathBuf::from("/abs/my agent")
        );
        assert_eq!(
            resolve(Some("file://localhost/abs/agent")),
            PathBuf::from("/abs/agent")
        );
        assert!(
            resolve_agent_dir(
                Some("file://host/abs".into()),
                || Ok(home.clone()),
                || Ok(cwd.clone())
            )
            .is_err()
        );
        // Neither HOME nor cwd is consulted when the value does not need it.
        assert_eq!(
            resolve_agent_dir(
                Some("/abs".into()),
                || Err("no home".into()),
                || Err("no cwd".into())
            )
            .unwrap(),
            PathBuf::from("/abs")
        );
    }
}
