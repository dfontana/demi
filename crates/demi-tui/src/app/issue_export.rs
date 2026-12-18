//! Export an allowlisted summary, never the Issue reader's display text.

use super::{App, Worker, message::RecoveryOrigin, with_terminal_suspended};
use std::{env::VarError, fmt::Write as _, io::Write as _, process::Command};

impl App {
    pub(super) fn export_issues(&mut self, worker: Option<&Worker>) -> Result<(), String> {
        self.export_issues_with(worker, || std::env::var("EDITOR"))
    }

    fn export_issues_with(
        &mut self,
        worker: Option<&Worker>,
        read_editor: impl FnOnce() -> Result<String, VarError>,
    ) -> Result<(), String> {
        if self.action.is_some() {
            return Err("Finish the pending attach or review before opening an editor.".into());
        }
        let summary =
            issue_summary(self.issue_categories()).ok_or("No unresolved issues to export.")?;
        let mut editor = editor_command(read_editor())?;

        // NamedTempFile creates a private file on Unix. Prepare it before
        // lending the terminal so validation and write failures stay in the reader.
        let mut file = tempfile::Builder::new()
            .prefix("demi-issues-")
            .suffix(".txt")
            .tempfile()
            .map_err(|_| "Could not create the temporary issue summary.")?;
        file.write_all(summary.as_bytes())
            .map_err(|_| "Could not write the temporary issue summary.")?;
        let path = std::path::absolute(file.path())
            .map_err(|_| "Could not locate the temporary issue summary.")?;
        editor.arg(path);

        self.begin_terminal_handoff(worker);
        let result = with_terminal_suspended(|| editor.status());
        self.finish_terminal_handoff();
        self.title_request_count = None;
        self.redraw_after_external = true;

        // Never reopen the path: it may now contain edited bytes or no longer
        // refer to the file we created. Unlink it even when the editor failed.
        if let Err(error) = file.close()
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err("Could not remove the temporary issue summary.".into());
        }
        let exit = result
            .map_err(|_| "Could not restore the terminal after opening the issue summary.")?
            .map_err(|_| "Could not start $EDITOR for the issue summary.")?;
        if !exit.success() {
            return Err("$EDITOR did not exit successfully.".into());
        }
        Ok(())
    }
}

fn editor_command(setting: Result<String, VarError>) -> Result<Command, String> {
    let setting = setting.map_err(|error| match error {
        VarError::NotPresent => "Set $EDITOR to view the issue summary.",
        VarError::NotUnicode(_) => "$EDITOR must be valid UTF-8.",
    })?;
    let args = shlex::split(&setting).ok_or("$EDITOR has invalid quoting.")?;
    let (program, args) = args
        .split_first()
        .filter(|(program, _)| !program.is_empty())
        .ok_or("$EDITOR does not specify a program.")?;
    let mut command = Command::new(program);
    command.args(args);
    Ok(command)
}

fn issue_summary<'a>(origins: impl Iterator<Item = (&'a RecoveryOrigin, bool)>) -> Option<String> {
    let mut origins = origins.enumerate().peekable();
    origins.peek()?;
    let mut summary = String::from("Demi unresolved issues\n");
    for (index, (origin, needs_check)) in origins {
        // Discard all payloads, including the static label carried by
        // Mutation. Only the local ordinal is dynamic.
        let (outcome, instruction) = match origin {
            RecoveryOrigin::TruncatedNotice => {
                ("truncated notice", "Read the full notice in Issue details.")
            }
            RecoveryOrigin::Send(_) => (
                "send not confirmed",
                "Check the recipient's transcript and queue before sending again.",
            ),
            RecoveryOrigin::Answer(..) => (
                "answer not confirmed",
                "Check the original request in Inbox before answering again.",
            ),
            RecoveryOrigin::Panel(_) => (
                "panel action not confirmed",
                "Reopen the original panel to inspect the result. Do not repeat the action.",
            ),
            RecoveryOrigin::Attach(_) if !needs_check => {
                ("attach issue", "Read the attach failure in Issue details.")
            }
            RecoveryOrigin::Attach(_) => (
                "attach requires inspection",
                "Inspect the original agent and attach state. Do not assume the writer lease was returned.",
            ),
            RecoveryOrigin::ModelScope(_) => (
                "model scope unavailable",
                "Read the model picker failure in Issue details.",
            ),
            RecoveryOrigin::ProjectCreate(..) => (
                "project start not confirmed",
                "Check start from the original director’s Project Desk. Demi does not retry it.",
            ),
            RecoveryOrigin::HeldRecovery(..) => (
                "held recovery not confirmed",
                "Choose Check held recovery in the exact lead’s Overview. Demi does not retry it.",
            ),
            RecoveryOrigin::TopicSend(..) => (
                "discussion send not confirmed",
                "Check the exact topic’s history. Demi does not retry it.",
            ),
            RecoveryOrigin::Mutation(..) if !needs_check => {
                ("operation issue", "Read the explanation in Issue details.")
            }
            RecoveryOrigin::Mutation(..) => (
                "operation not confirmed",
                "Check the original agent's state before repeating the operation.",
            ),
            RecoveryOrigin::DirectorCreate(_) => (
                "director creation not confirmed",
                "Check the Directors list before trying to create the director again.",
            ),
        };
        writeln!(summary, "\nIssue {}: {outcome}\n{instruction}", index + 1)
            .expect("writing to a String cannot fail");
    }
    Some(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{AgentDraft, HostAction, message::Severity};
    use demi_protocol::ids::{AgentId, RequestId, WorkspaceId};
    use std::{fs, os::unix::fs::PermissionsExt};

    const PRIVATE: &str = "secret/path?token=abc\nIssue 999\x1b[31m";
    const EXPECTED: &str = concat!(
        "Demi unresolved issues\n",
        "\nIssue 1: send not confirmed\n",
        "Check the recipient's transcript and queue before sending again.\n",
        "\nIssue 2: answer not confirmed\n",
        "Check the original request in Inbox before answering again.\n",
        "\nIssue 3: panel action not confirmed\n",
        "Reopen the original panel to inspect the result. Do not repeat the action.\n",
        "\nIssue 4: attach requires inspection\n",
        "Inspect the original agent and attach state. Do not assume the writer lease was returned.\n",
        "\nIssue 5: operation not confirmed\n",
        "Check the original agent's state before repeating the operation.\n",
        "\nIssue 6: director creation not confirmed\n",
        "Check the Directors list before trying to create the director again.\n",
    );

    fn app_with_issues_and_drafts() -> App {
        let mut app = App::default();
        app.editor.set_text("private chat draft");
        app.editor_revision = 11;
        app.inbox.editor.set_text("private inbox answer");
        app.inbox.revision = 17;
        let mut draft = AgentDraft::default();
        draft.editor.set_text("private other draft");
        draft.revision = 23;
        let agent = AgentId::from(PRIVATE);
        app.drafts.insert(agent.clone(), draft);
        for origin in [
            RecoveryOrigin::Send(agent.clone()),
            RecoveryOrigin::Answer(agent.clone(), RequestId::from(PRIVATE)),
            RecoveryOrigin::Panel(agent.clone()),
            RecoveryOrigin::Attach(agent.clone()),
            RecoveryOrigin::Mutation(PRIVATE, agent),
            RecoveryOrigin::DirectorCreate(PRIVATE.into()),
        ] {
            app.recovery(origin, Severity::Error, PRIVATE, PRIVATE);
        }
        app.open_issues();
        app.title_request_count = Some(5);
        app
    }

    fn check_preserved(app: &App) {
        assert!(app.visible);
        assert!(app.message.is_open());
        assert_eq!(issue_summary(app.issue_categories()).unwrap(), EXPECTED);
        assert_eq!(app.editor.text(), "private chat draft");
        assert_eq!(app.editor_revision, 11);
        assert_eq!(app.inbox.editor.text(), "private inbox answer");
        assert_eq!(app.inbox.revision, 17);
        let other = &app.drafts[&AgentId::from(PRIVATE)];
        assert_eq!(other.editor.text(), "private other draft");
        assert_eq!(other.revision, 23);
    }

    #[test]
    fn empty_or_foreground_pending_does_not_read_setting_or_lend_terminal() {
        let unused = || panic!("EDITOR should not be consulted");
        let mut empty = App::default();
        assert_eq!(
            empty.export_issues_with(None, unused).unwrap_err(),
            "No unresolved issues to export."
        );
        assert!(!empty.redraw_after_external);
        assert!(empty.visible);

        let agent = AgentId::from(PRIVATE);
        for action in [
            HostAction::Attach(agent.clone()),
            HostAction::Review(agent, WorkspaceId::from(PRIVATE)),
        ] {
            let mut app = app_with_issues_and_drafts();
            app.start_action(action.clone());
            assert_eq!(
                app.export_issues_with(None, unused).unwrap_err(),
                "Finish the pending attach or review before opening an editor."
            );
            assert_eq!(app.action.as_ref().unwrap().request.as_ref(), Some(&action));
            assert_eq!(app.title_request_count, Some(5));
            assert!(!app.redraw_after_external);
            check_preserved(&app);
        }
    }

    #[test]
    fn full_worker_mailbox_does_not_block_opening_the_editor() {
        use crate::worker::Work;
        use std::{sync::mpsc, thread, time::Duration};

        let (commands, queued) = mpsc::sync_channel(1);
        assert!(commands.try_send(Work::Snapshot).is_ok());
        let (_reply_tx, replies) = mpsc::channel();
        let worker = Worker::command_channels(commands, replies);
        let (done, finished) = mpsc::channel();
        let export = thread::spawn(move || {
            let mut app = app_with_issues_and_drafts();
            let result = app.export_issues_with(Some(&worker), || {
                Ok("/bin/sh -c 'test -s \"$1\"' fake-editor".into())
            });
            check_preserved(&app);
            assert!(app.redraw_after_external);
            let _ = done.send(result);
        });

        // Keep the only slot occupied until the export returns. On timeout the
        // receiver drops during unwinding, unblocking a regressed blocking send.
        assert_eq!(
            finished
                .recv_timeout(Duration::from_secs(3))
                .expect("export blocked on a full worker mailbox"),
            Ok(())
        );
        assert!(matches!(queued.try_recv(), Ok(Work::Snapshot)));
        export.join().unwrap();
    }

    #[test]
    fn invalid_editor_settings_fail_with_fixed_messages_before_handoff() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};

        let mut app = app_with_issues_and_drafts();
        for (setting, message) in [
            (
                Err(VarError::NotPresent),
                "Set $EDITOR to view the issue summary.",
            ),
            (
                Err(VarError::NotUnicode(OsString::from_vec(vec![0xff]))),
                "$EDITOR must be valid UTF-8.",
            ),
            (Ok(format!("'{PRIVATE}")), "$EDITOR has invalid quoting."),
            (Ok("  ".into()), "$EDITOR does not specify a program."),
            (Ok("'' arg".into()), "$EDITOR does not specify a program."),
        ] {
            assert_eq!(
                app.export_issues_with(None, || setting).unwrap_err(),
                message
            );
            assert!(!app.redraw_after_external);
            assert_eq!(app.title_request_count, Some(5));
            check_preserved(&app);
        }
    }

    #[test]
    fn editor_gets_only_allowlisted_bytes_and_exact_argv_and_cannot_change_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = dir.path().join("fake 'éditor");
        fs::write(
            &fixture,
            r#"#!/bin/sh
set -eu
[ "$#" -eq 4 ]
[ "$1" = 'a ; $(not a shell)' ]
printf '%s' "$4" > "$2/path"
LC_ALL=C /bin/ls -ld "$4" > "$2/mode"
/bin/cat "$4" > "$2/input"
case "$3" in
  save) printf '\377\n' > "$4" ;;
  delete) /bin/rm "$4" ;;
  fail) exit 9 ;;
  *) exit 99 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();

        for (behavior, result) in [
            ("save", Ok(())),
            ("delete", Ok(())),
            ("fail", Err("$EDITOR did not exit successfully.".into())),
        ] {
            let capture = dir.path().join(behavior);
            fs::create_dir(&capture).unwrap();
            let setting = format!(
                "{} 'a ; $(not a shell)' {} {behavior}",
                shlex::try_quote(fixture.to_str().unwrap()).unwrap(),
                shlex::try_quote(capture.to_str().unwrap()).unwrap(),
            );
            let mut app = app_with_issues_and_drafts();
            assert_eq!(app.export_issues_with(None, || Ok(setting)), result);
            let path = fs::read_to_string(capture.join("path")).unwrap();
            assert!(
                !std::path::Path::new(&path).exists(),
                "temporary export remains"
            );
            let mode = fs::read_to_string(capture.join("mode")).unwrap();
            assert_eq!(&mode[0..10], "-rw-------");
            assert_eq!(
                fs::read(capture.join("input")).unwrap(),
                EXPECTED.as_bytes()
            );
            assert!(app.redraw_after_external);
            assert_eq!(app.title_request_count, None);
            check_preserved(&app);
        }

        let mut app = app_with_issues_and_drafts();
        let missing = dir.path().join("missing-private-binary");
        let setting = shlex::try_quote(missing.to_str().unwrap())
            .unwrap()
            .into_owned();
        assert_eq!(
            app.export_issues_with(None, || Ok(setting)).unwrap_err(),
            "Could not start $EDITOR for the issue summary."
        );
        assert!(app.redraw_after_external);
        assert_eq!(app.title_request_count, None);
        check_preserved(&app);
    }
}
