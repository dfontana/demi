//! Small helpers: errors, clocks and ids.

use std::fmt::Display;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use demi_protocol::ids::Timestamp;

pub type Result<T> = std::result::Result<T, String>;

/// Canonicalize a path when possible; otherwise keep it as written.
pub(crate) fn canonicalize_or_keep(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

/// Creates `dir` and its parents; the Demi-owned levels are 0700.
pub(crate) fn private_dirs(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(ctx("mkdir"))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(ctx("chmod"))
}

/// `map_err(ctx("what"))` turns any error into "what: error".
pub fn ctx<E: Display>(what: &str) -> impl FnOnce(E) -> String + '_ {
    move |e| format!("{what}: {e}")
}

pub fn now() -> Timestamp {
    Timestamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0),
    )
}

/// `YYYY-MM-DD HH:MM UTC`, for messages to agents.
pub fn iso8601(t: Timestamp) -> String {
    let secs = t.0 / 1000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60
    )
}

/// A ULID: 48 bits of milliseconds then 80 random bits, in Crockford
/// base32. Sortable by creation time; short enough for socket paths.
pub fn ulid() -> Result<String> {
    let mut random = [0u8; 10];
    // /dev/urandom exists on Linux and macOS alike.
    let file = std::fs::File::open("/dev/urandom").map_err(ctx("open /dev/urandom"))?;
    read_ulid_entropy(file, &mut random)?;
    Ok(ulid_from_random(now().0, random))
}

fn read_ulid_entropy(mut reader: impl Read, random: &mut [u8; 10]) -> Result<()> {
    reader.read_exact(random).map_err(ctx("read /dev/urandom"))
}

fn ulid_from_random(timestamp: u64, random: [u8; 10]) -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut n: u128 = u128::from(timestamp) << 80;
    for (i, b) in random.iter().enumerate() {
        n |= u128::from(*b) << (8 * (9 - i));
    }
    (0..26)
        .rev()
        .map(|i| ALPHABET[((n >> (5 * i)) & 31) as usize] as char)
        .collect()
}

/// `path` with `.` and `..` components resolved as written (no symlink
/// lookups); `..` at the root stays at the root.
pub fn lexical_normalize(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(c),
            },
            other => out.push(other),
        }
    }
    out
}

/// `path`'s position inside `root` (empty for `root` itself), comparing as
/// written and then canonically (symlinks, `..`); `None` when outside.
pub fn relative_within(
    path: &std::path::Path,
    root: &std::path::Path,
) -> Option<std::path::PathBuf> {
    if let Ok(rel) = path.strip_prefix(root)
        && !rel
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Some(rel.to_owned());
    }
    let (path, root) = (
        std::fs::canonicalize(path).ok()?,
        std::fs::canonicalize(root).ok()?,
    );
    path.strip_prefix(&root).ok().map(std::path::Path::to_owned)
}

/// `path` is `root` or lies below it (see [`relative_within`]).
pub fn path_within(path: &std::path::Path, root: &std::path::Path) -> bool {
    relative_within(path, root).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_or_keep_resolves_symlinks_and_preserves_unresolved_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            canonicalize_or_keep(&link),
            std::fs::canonicalize(&target).unwrap()
        );

        let missing = link.join("missing/../still-missing");
        assert_eq!(
            canonicalize_or_keep(&missing).as_os_str(),
            missing.as_os_str()
        );
        let relative = Path::new(tmp.path().file_name().unwrap()).join("../missing");
        assert_eq!(
            canonicalize_or_keep(&relative).as_os_str(),
            relative.as_os_str()
        );
    }

    #[test]
    fn private_dirs_creates_and_repairs_only_the_requested_path() {
        let tmp = tempfile::tempdir().unwrap();
        let ancestor = tmp.path().join("ancestor");
        std::fs::create_dir(&ancestor).unwrap();
        std::fs::set_permissions(&ancestor, std::fs::Permissions::from_mode(0o751)).unwrap();
        let intermediate = ancestor.join("created");
        let target = intermediate.join("target");

        private_dirs(&target).unwrap();
        assert!(target.is_dir());
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            ancestor.metadata().unwrap().permissions().mode() & 0o777,
            0o751
        );

        std::fs::set_permissions(&intermediate, std::fs::Permissions::from_mode(0o751)).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_dirs(&target).unwrap();
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            intermediate.metadata().unwrap().permissions().mode() & 0o777,
            0o751
        );
        assert_eq!(
            ancestor.metadata().unwrap().permissions().mode() & 0o777,
            0o751
        );
    }

    #[test]
    fn lexical_normalize_resolves_dots_as_written() {
        use std::path::Path;
        for (input, want) in [
            ("/repo/sub/../..", "/"),
            ("/repo/./sub/../x", "/repo/x"),
            ("/..", "/"),
            ("/repo/sub/", "/repo/sub"),
        ] {
            assert_eq!(
                lexical_normalize(Path::new(input)),
                Path::new(want),
                "{input}"
            );
        }
    }

    #[test]
    fn formats_utc_times() {
        assert_eq!(iso8601(Timestamp(0)), "1970-01-01 00:00 UTC");
        assert_eq!(
            iso8601(Timestamp(1_709_210_096_000)),
            "2024-02-29 12:34 UTC"
        );
    }

    #[test]
    fn ulids_are_unique_and_sort_by_time() {
        let a = ulid().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = ulid().unwrap();
        assert_eq!(a.len(), 26);
        assert!(a < b, "{a} {b}");
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn ulid_preserves_timestamp_and_random_byte_order() {
        assert_eq!(
            ulid_from_random(0x0102_0304_0506, [0; 10]),
            "01081G81860000000000000000"
        );
        assert_eq!(
            ulid_from_random(0, [0xff; 10]),
            "0000000000ZZZZZZZZZZZZZZZZ"
        );
    }

    #[test]
    fn ulid_entropy_errors_are_contextual() {
        let mut random = [0; 10];
        let err = read_ulid_entropy(&b"short"[..], &mut random).unwrap_err();
        assert!(err.starts_with("read /dev/urandom:"));
    }
}
