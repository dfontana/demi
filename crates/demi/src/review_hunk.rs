//! Safe, manual Hunk command formatting for feature review.
//!
//! This module deliberately does not invoke Hunk, inspect its session state, or
//! claim that an existing window has the requested repository/diff loaded.

use std::path::Path;

/// Commands the owner may run manually in a shell. A reload is only offered
/// when an exact, previously saved Hunk session ID was supplied; it is advice,
/// not proof that the session is still open or belongs to this review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HunkCommands {
    pub(crate) open: String,
    pub(crate) bound: Option<BoundCommands>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BoundCommands {
    pub(crate) inspect: String,
    pub(crate) reload: String,
}

/// Format explicit Hunk commands for full jj commit IDs and a canonical repo
/// path. No command is executed and no loaded Hunk session is verified.
///
/// `session_id`, when present, is the exact saved ID supplied by the caller.
/// In Hunk 0.25 `--source` gives the replacement diff's working directory; it
/// is not a way to select or verify the session's repository.
pub(crate) fn commands(
    canonical_repo: &Path,
    base: &str,
    tip: &str,
    session_id: Option<&str>,
) -> Result<HunkCommands, String> {
    if !canonical_repo.is_absolute() {
        return Err("Hunk review requires an absolute canonical repository path".into());
    }
    let repo = canonical_repo
        .to_str()
        .ok_or_else(|| "Hunk review repository path is not valid UTF-8".to_owned())?;
    if repo.chars().any(char::is_control) {
        return Err("Hunk review repository path must contain no control characters".into());
    }
    validate_commit_id("base", base)?;
    validate_commit_id("tip", tip)?;

    let repo = shell_quote(repo);
    let base = shell_quote(base);
    let tip = shell_quote(tip);
    let open = format!("cd {repo} && hunk diff {base} {tip}");
    let bound = session_id
        .map(|id| {
            if id.is_empty()
                || id.len() > 256
                || id.starts_with('-')
                || id.chars().any(|ch| ch.is_control() || ch.is_whitespace())
            {
                return Err(
                    "invalid saved Hunk session ID: use the exact non-option window ID".to_owned(),
                );
            }
            let id = shell_quote(id);
            Ok(BoundCommands {
                inspect: format!("hunk session get {id} --json"),
                reload: format!(
                    "cd {repo} && hunk session reload {id} --source {repo} -- diff {base} {tip}"
                ),
            })
        })
        .transpose()?;

    Ok(HunkCommands { open, bound })
}

fn validate_commit_id(label: &str, value: &str) -> Result<(), String> {
    if value.len() != 40
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(format!(
            "Hunk review {label} must be a full lowercase 40-hex commit ID"
        ));
    }
    Ok(())
}

/// Quote one UTF-8 argument for a POSIX-like interactive shell.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
    const TIP: &str = "89abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn formats_new_diff_and_optional_exact_session_reload() {
        let commands = commands(
            Path::new("/work/repo with spaces"),
            BASE,
            TIP,
            Some("session-123"),
        )
        .unwrap();
        assert_eq!(
            commands.open,
            "cd '/work/repo with spaces' && hunk diff '0123456789abcdef0123456789abcdef01234567' '89abcdef0123456789abcdef0123456789abcdef'"
        );
        let bound = commands.bound.unwrap();
        assert_eq!(bound.inspect, "hunk session get 'session-123' --json");
        assert_eq!(
            bound.reload,
            "cd '/work/repo with spaces' && hunk session reload 'session-123' --source '/work/repo with spaces' -- diff '0123456789abcdef0123456789abcdef01234567' '89abcdef0123456789abcdef0123456789abcdef'"
        );
    }

    #[test]
    fn omits_reload_without_saved_session_id() {
        let commands = commands(Path::new("/repo"), BASE, TIP, None).unwrap();
        assert_eq!(
            commands.open,
            format!("cd '/repo' && hunk diff '{BASE}' '{TIP}'")
        );
        assert_eq!(commands.bound, None);
    }

    #[test]
    fn shell_quotes_repository_and_session_values() {
        let commands = commands(
            Path::new("/repo/owner's work"),
            BASE,
            TIP,
            Some("session'one'"),
        )
        .unwrap();
        assert!(
            commands
                .open
                .starts_with("cd '/repo/owner'\\''s work' && hunk diff ")
        );
        assert!(
            commands
                .bound
                .unwrap()
                .reload
                .contains("reload 'session'\\''one'\\''' --source")
        );
    }

    #[test]
    fn rejects_noncanonical_shape_and_option_like_commit_inputs() {
        assert!(commands(Path::new("relative/repo"), BASE, TIP, None).is_err());
        assert!(commands(Path::new("/repo"), "-bad", TIP, None).is_err());
        assert!(commands(Path::new("/repo"), BASE, "../bad", None).is_err());
    }

    #[test]
    fn rejects_control_characters_in_repository_and_session_id() {
        assert!(commands(Path::new("/repo\nnext"), BASE, TIP, None).is_err());
        for invalid in ["session\nnext", "--help", "two words", ""] {
            assert!(commands(Path::new("/repo"), BASE, TIP, Some(invalid)).is_err());
        }
    }
}
