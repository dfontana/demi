//! Small helpers: errors, clocks and ids.

use std::fmt::Display;
use std::io::Read;
use std::time::{SystemTime, UNIX_EPOCH};

use demi_protocol::ids::Timestamp;

pub type Result<T> = std::result::Result<T, String>;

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
pub fn ulid() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut random = [0u8; 10];
    // /dev/urandom exists on Linux and macOS alike.
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut random))
        .expect("read /dev/urandom");
    let mut n: u128 = u128::from(now().0) << 80;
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
        let a = ulid();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = ulid();
        assert_eq!(a.len(), 26);
        assert!(a < b, "{a} {b}");
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
    }
}
