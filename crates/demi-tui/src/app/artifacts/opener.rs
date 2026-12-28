//! Local desktop action. Never put a bearer URL or launcher diagnostics in a
//! notice, and never retry a launch that may have reached the desktop.

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use super::{App, Focus, Severity};
use crate::app::InputOwner;

const OPENING: &str = "Opening on host…";
const PENDING: &str = "Open pending on host · y copies URL";
const FAILED: &str = "Open failed · y copies URL";

#[derive(Default)]
pub(super) struct Opener {
    // One launcher can wait for its application to exit. Reap it separately
    // from terminal input and the serialized daemon worker, without a timeout
    // that could cause us to report success or try a second launcher.
    pending: Option<Pending>,
}

struct Pending {
    selection: (u64, usize),
    result: Receiver<bool>,
}

impl App {
    pub(super) fn open_artifact_url(&mut self, url: String) {
        let shelf = &mut self.artifacts;
        if shelf.opener.pending.is_some() {
            self.notice(Severity::Info, PENDING);
            return;
        }
        let (sender, result) = mpsc::channel();
        let started = thread::Builder::new()
            .name("artifact-open".into())
            .spawn(move || {
                let _ = sender.send(launch(&url));
            });
        if started.is_err() {
            self.notice(Severity::Warning, FAILED);
            return;
        }
        shelf.opener.pending = Some(Pending {
            selection: (shelf.generation, shelf.index),
            result,
        });
        self.notice(Severity::Info, OPENING);
    }

    pub(in crate::app) fn tick_artifact_opener(&mut self) {
        let shelf = &mut self.artifacts;
        let Some(pending) = &shelf.opener.pending else {
            return;
        };
        let sent = match pending.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            result => result.unwrap_or(false),
        };
        let same = pending.selection == (shelf.generation, shelf.index);
        shelf.opener.pending = None;
        // Never overwrite a newer action's feedback, or report on a different row.
        if same
            && self.focus == Focus::Artifacts
            && self.input_owner() == InputOwner::Pane
            && self
                .message
                .notice_snapshot(std::time::Instant::now())
                .as_deref()
                .is_none_or(|text| matches!(text, OPENING | PENDING))
        {
            if sent {
                self.notice(Severity::Info, "Open request sent on host");
            } else {
                self.notice(Severity::Warning, FAILED);
            }
        }
    }
}

fn desktop_command(url: &str) -> Option<Command> {
    // Do not pass on a value the URL parser had to repair (bad escapes,
    // embedded credentials, control characters, missing slashes, etc.).
    // Keep the original receipt, not a normalized or re-encoded version.
    let repaired = std::cell::Cell::new(false);
    let parsed = url::Url::options()
        .syntax_violation_callback(Some(&|_| repaired.set(true)))
        .parse(url)
        .ok()?;
    if repaired.get() || !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return None;
    }
    // Let the crate construct the platform arguments. Allow a single desktop
    // opener, never a shell, WSL bridge or fallback application.
    open::commands(url).into_iter().find(|candidate| {
        matches!(
            candidate.get_program().to_str(),
            Some("xdg-open" | "/usr/bin/open")
        )
    })
}

fn launch(url: &str) -> bool {
    let Some(mut command) = desktop_command(url) else {
        return false;
    };
    #[cfg(any(test, feature = "integration-test-support"))]
    if let Some(program) = crate::app::test_support::ARTIFACT_OPENER.get() {
        if !program.is_absolute() {
            return false;
        }
        let mut fake = Command::new(program);
        fake.args(command.get_args());
        command = fake;
    } else if cfg!(test) {
        // An unconfigured unit test must never start a desktop application.
        return false;
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn a_late_launcher_cannot_confirm_another_selection_or_overwrite_copy() {
        let mut app = crate::app::test_support::app();
        app.focus = Focus::Artifacts;
        for (index, previous) in [(1, OPENING), (0, "Copied artifact URL"), (0, OPENING)] {
            app.notice(Severity::Info, previous);
            let (tx, result) = mpsc::channel();
            app.artifacts.opener.pending = Some(Pending {
                selection: (app.artifacts.generation, index),
                result,
            });
            app.tick_artifact_opener();
            assert!(app.artifacts.opener.pending.is_some());
            tx.send(true).unwrap();
            app.tick_artifact_opener();
            assert!(app.artifacts.opener.pending.is_none());
            let expected = if index == 0 && previous == OPENING {
                "Open request sent on host"
            } else {
                previous
            };
            assert_eq!(app.notice_text(), expected);
        }
    }

    #[test]
    fn launcher_gets_the_original_web_url_as_one_argument() {
        for url in [
            "http://[::1]:8080/r/Review/",
            "https://example.invalid/%2F?q=one&x=$two#frag",
        ] {
            let command = desktop_command(url).unwrap();
            let args = command.get_args().collect::<Vec<_>>();
            match command.get_program().to_str() {
                Some("xdg-open") => assert_eq!(args, [OsStr::new(url)]),
                Some("/usr/bin/open") => assert_eq!(args, [OsStr::new("--"), OsStr::new(url)]),
                _ => panic!("unexpected desktop command"),
            }
        }
    }

    #[test]
    fn never_hand_a_local_file_option_or_non_web_reference_to_the_opener() {
        for bad in [
            "",
            "-a",
            "file:///private",
            "javascript:alert(1)",
            "http:/path",
            "//example.invalid/",
            "https:///not-a-host",
            "http://",
            "https://example.invalid:99999/",
            "http://a b/",
            "https://a\nb/",
            "https://user@host/",
            "http://@example.invalid/",
            "https://example.invalid/%Z",
            "http:\\\\host/path",
        ] {
            assert!(desktop_command(bad).is_none());
        }
    }
}
