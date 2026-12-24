//! Infrastructure checks from the caller's environment. No startup path, database or inventory.

use std::ffi::OsStr;
use std::fmt::Display;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::Path;

use demi_daemon::config;
use demi_daemon::paths::Paths;
use demi_daemon::util::Result;
use demi_daemon::workspace::Jj;
use demi_protocol::env::{CommandEnv, has_command_program};
use demi_render::theme;
use demi_tui::{Capability, TerminalProbe, probe_terminal};
use nix::unistd::{AccessFlags, access};
use ratatui::backend::IntoCrossterm;
use ratatui::crossterm::style::{ContentStyle, StyledContent};
use ratatui::style::Style;

use crate::client::{Client, DaemonProbe};

pub(super) fn run(paths: &Paths) -> Result<()> {
    let report = Report::new();
    outln!(
        "{}",
        report.styled(concat!("Demi ", env!("CARGO_PKG_VERSION")), theme::OWNER)
    );
    outln!();
    report.title("Paths", " (caller environment; need not exist):");
    let config = config::config_path()?;
    for (label, path) in [
        ("Config:", config.as_path()),
        ("SQLite:", &paths.db()),
        ("State root:", &paths.state),
        ("Data root:", &paths.data),
        ("Cache root:", &paths.cache),
        ("Workspaces:", &paths.workspaces()),
        ("Daemon log:", &paths.daemon_log()),
        ("Runtime:", &paths.runtime),
        ("Daemon socket:", &paths.socket()),
    ] {
        report.row(label, format_args!("{path:?}"));
    }

    outln!();
    report.title(
        "Runtime executables",
        " (caller config, working directory and PATH; not daemon's):",
    );
    let path = std::env::var_os("PATH");
    let path = path.as_deref();
    report.finding(
        "Pi (core):",
        prefix(config::pi_command(CommandEnv::Caller), path),
    );
    report.finding("jj (workspaces):", executable(&Jj::default().program, path));
    report.finding(
        "zmx (attach):",
        prefix(config::zmx_command(CommandEnv::Caller), path),
    );
    let (ntfy, review) = optional(&config, path);
    report.finding("curl (ntfy):", ntfy);
    report.finding("Viewer (review):", review);

    outln!();
    report.terminal();

    let status = match Client::probe(paths) {
        DaemonProbe::NoSocket => Finding("not running (no socket at this location)", theme::MUTED),
        DaemonProbe::Unreachable => Finding("unreachable (no valid hello reply)", theme::ERROR),
        DaemonProbe::Incompatible => {
            Finding("incompatible (hello protocol mismatch)", theme::ERROR)
        }
        DaemonProbe::Reachable => Finding("running (compatible hello)", theme::OK),
    };
    outln!();
    report.finding("Daemon:", status);
    Ok(())
}

/// Share the TUI palette, but emit only text and SGR styling. The report
/// stays in normal scrollback and wraps naturally at the terminal edge.
struct Report {
    color: bool,
}

impl Report {
    fn new() -> Self {
        Self {
            color: io::stdout().is_terminal()
                && std::env::var_os("TERM").is_some_and(|term| !term.is_empty() && term != "dumb")
                && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()),
        }
    }

    fn styled<T: Display>(&self, content: T, style: Style) -> StyledContent<T> {
        let style: ContentStyle = if self.color {
            style.into_crossterm()
        } else {
            ContentStyle::default()
        };
        style.apply(content)
    }

    fn title(&self, title: &str, note: &str) {
        let title = self.styled(title, theme::OWNER);
        let note = self.styled(note, theme::MUTED);
        outln!("{title}{note}");
    }

    fn row(&self, label: &str, value: impl Display) {
        outln!(
            " {} {value}",
            self.styled(format_args!(" {label:<17}"), theme::FOOTER_BADGE)
        );
    }

    fn terminal(&self) {
        let skip = match probe_terminal(|direct| {
            let note = if direct {
                " (checking this path; wait before typing):"
            } else {
                " (possible relay; checking status only; wait before typing):"
            };
            self.title("Terminal", note);
        }) {
            Ok(TerminalProbe::Checked {
                clipboard,
                drops,
                desktop,
                status,
            }) => {
                let text_fallback = matches!(
                    clipboard,
                    Some(Capability::Unsupported | Capability::TimedOut | Capability::UnknownMode)
                );
                for (label, answer) in [
                    ("Clipboard 5522:", clipboard),
                    ("Drops 72:", drops),
                    ("Desktop 99:", desktop),
                    ("Status 7501:", Some(status)),
                ] {
                    if let Some(answer) = answer {
                        self.finding(label, capability(answer));
                    }
                }
                if text_fallback {
                    self.finding(
                        "Text copy:",
                        Finding("OSC 52 fallback (not tested; no receipt)", theme::MUTED),
                    );
                }
                return;
            }
            Ok(TerminalProbe::NoForegroundTty) => {
                "skipped (requires one foreground tty for input and output)"
            }
            Ok(TerminalProbe::Dumb) => "skipped (empty or dumb TERM)",
            Ok(TerminalProbe::Busy) => "skipped (tty in use or input pending)",
            Err(_) => "probe unavailable (tty error)",
        };
        self.finding("Terminal:", Finding(skip, theme::MUTED));
    }

    fn finding(&self, label: &str, finding: Finding) {
        self.row(label, self.styled(finding.0, finding.1));
    }
}

#[derive(Clone, Copy)]
struct Finding(&'static str, Style);

fn capability(answer: Capability) -> Finding {
    match answer {
        Capability::Supported => Finding("supported", theme::OK),
        Capability::TextWritesOnly => Finding("text writes only", theme::MUTED),
        Capability::Unsupported => Finding("unsupported", theme::ATTENTION),
        Capability::UnknownMode => Finding("unverified (unrecognized mode)", theme::MUTED),
        Capability::MissingBody => Finding("limited (no message body)", theme::ATTENTION),
        Capability::MissingUnfocused => Finding("limited (no o=unfocused)", theme::ATTENTION),
        Capability::MissingStatusFields => {
            Finding("limited (missing states or kinds)", theme::ATTENTION)
        }
        Capability::NotAdvertised => Finding("not advertised before DA1", theme::ATTENTION),
        Capability::TimedOut => Finding("unverified (timed out)", theme::MUTED),
    }
}

fn optional(config: &Path, path: Option<&OsStr>) -> (Finding, Finding) {
    const ABSENT: Finding = Finding("not configured", theme::MUTED);
    const INVALID: Finding = Finding("invalid or unreadable config", theme::ERROR);
    let Ok(commands) = config::optional_commands(config) else {
        return (INVALID, INVALID);
    };
    let ntfy = match commands.ntfy_configured {
        Ok(true) => executable(Path::new(config::NTFY_PROGRAM), path),
        Ok(false) => ABSENT,
        Err(_) => INVALID,
    };
    let review = match commands.review {
        Ok(Some(argv)) => executable(Path::new(&argv[0]), path),
        Ok(None) => ABSENT,
        Err(_) => INVALID,
    };
    (ntfy, review)
}

fn prefix(argv: Result<Vec<String>>, path: Option<&OsStr>) -> Finding {
    match argv {
        Ok(argv) if has_command_program(&argv) => executable(Path::new(&argv[0]), path),
        _ => Finding("invalid command override", theme::ERROR),
    }
}

fn executable(program: &Path, path: Option<&OsStr>) -> Finding {
    let mut found = false;
    let mut check = |candidate: &Path| match fs::metadata(candidate) {
        Ok(meta) => {
            found = true;
            meta.is_file() && access(candidate, AccessFlags::X_OK).is_ok()
        }
        Err(e) => {
            found |= e.kind() == io::ErrorKind::PermissionDenied;
            false
        }
    };
    let available = if program.as_os_str().as_encoded_bytes().contains(&b'/') {
        check(program)
    } else if let Some(path) = path {
        std::env::split_paths(path).any(|dir| check(&dir.join(program)))
    } else {
        return Finding("not checked (PATH unset)", theme::ATTENTION);
    };
    if available {
        Finding("available", theme::OK)
    } else if found {
        Finding("missing (not executable or inaccessible)", theme::ATTENTION)
    } else {
        Finding("missing", theme::ATTENTION)
    }
}
