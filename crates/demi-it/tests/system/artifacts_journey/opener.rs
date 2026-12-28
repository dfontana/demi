//! Host opening through the built TUI, with no desktop process or clipboard.

use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

use super::{
    ESC, Fixture, GENERAL_DRAFT, NESTED, PRESS_ENTER, PRIMARY, PROJECT, REPEAT_ENTER, REVIEW,
    TuiPty, WAIT, WORKER, assert_one_clipboard_write, chat, draft, frame, general_scope,
    open_shelf, open_unpublish, scope, show, wait,
};
use crate::common::World;
use serde_json::Value;

const ENTER_DOWN: &[u8] = b"\x1b[13;1:1u";
const ENTER_UP: &[u8] = b"\x1b[13;1:3u";
const SUCCESS: &str = "Open request sent on host";
const FAILED: &str = "Open failed · y copies URL";
const STDOUT_MARKER: &str = "fake artifact opener stdout";
const STDERR_MARKER: &str = "fake artifact opener stderr";

pub(super) struct FakeOpener {
    root: PathBuf,
    program: PathBuf,
}

impl FakeOpener {
    pub(super) fn new(world: &World) -> Self {
        let root = world.path("fake desktop");
        fs::create_dir(&root).unwrap();
        let program = root.join("open review");
        // A space in the absolute program path is deliberate. The hook
        // replaces only the launcher, not the argv or process invocation.
        fs::write(
            &program,
            r#"#!/bin/sh
set -eu
root=${0%/*}
stdio=redirected
if [ -t 0 ] || [ -t 1 ] || [ -t 2 ]; then
    stdio=inherited-terminal
elif IFS= read -r input; then
    stdio=unexpected-input
fi
# Write a separate, atomically visible record for each process. This lets
# the PTY test count launches, including any undesired simultaneous one.
printf '%s\n' "$stdio" "$@" > "$root/call.$$.partial"
mv "$root/call.$$.partial" "$root/call.$$.args"
printf 'fake artifact opener stdout: %s\n' "$*"
printf 'fake artifact opener stderr: %s\n' "$*" >&2
polls=0
while [ -f "$root/hold" ]; do
    polls=$((polls + 1))
    [ "$polls" -lt 400 ] || exit 48
    sleep 0.05
done
if [ -f "$root/fail" ]; then exit 49; fi
"#,
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        Self { root, program }
    }

    pub(super) fn env(&self) -> (&str, &str) {
        ("DEMI_IT_ARTIFACT_OPENER", self.program.to_str().unwrap())
    }

    fn hold(&self) {
        fs::write(self.root.join("hold"), "").unwrap();
    }

    fn release(&self) {
        fs::remove_file(self.root.join("hold")).unwrap();
    }

    fn fail(&self) {
        fs::write(self.root.join("fail"), "").unwrap();
    }

    fn calls(&self) -> Vec<String> {
        fs::read_dir(&self.root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "args"))
            .map(|path| fs::read_to_string(path).unwrap())
            .collect()
    }

    pub(super) fn assert_not_called(&self) {
        assert!(self.calls().is_empty(), "unexpected host opener invocation");
    }

    fn assert_exactly_one(&self, receipt: &Value) {
        let calls = self.calls();
        assert_eq!(calls.len(), 1, "exactly one launcher process");
        let mut lines = calls[0].lines();
        assert_eq!(
            lines.next(),
            Some("redirected"),
            "private stdio with stdin EOF"
        );
        let args: Vec<_> = lines.collect();
        let url = receipt["url"].as_str().unwrap();
        assert!(
            args == [url] || args == ["--", url],
            "the launcher must get the exact URL as one argument (after only the native option separator, if any)"
        );
    }
}

impl Drop for FakeOpener {
    fn drop(&mut self) {
        // Do not strand a blocked process if a PTY assertion fails first.
        let _ = fs::remove_file(self.root.join("hold"));
    }
}

fn assert_private(tui: &TuiPty, receipt: &Value) {
    assert!(!tui.output_contains(STDOUT_MARKER.as_bytes()));
    assert!(!tui.output_contains(STDERR_MARKER.as_bytes()));
    assert!(
        !tui.output_contains(receipt["url"].as_str().unwrap().as_bytes()),
        "review URL leaked into PTY output"
    );
}

fn assert_no_clipboard_write(tui: &TuiPty) {
    assert!(!tui.output_contains(b"\x1b]52;"));
    assert!(!tui.output_contains(b"\x1b]5522;"));
}

#[test]
fn enter_opens_exact_host_url_once_and_leaves_shelf_live_while_pending() {
    let f = Fixture::new();
    let receipt = f.release(&f.primary, "General review");
    f.release(&f.peer, "Studio review"); // same key, different scope and URL
    let fake = FakeOpener::new(&f.world);
    fake.hold();
    let clipboard = f.world.path("clipboard");
    fs::write(&clipboard, "owner clipboard sentinel").unwrap();
    let mut tui = TuiPty::spawn(
        &f.world,
        24,
        120,
        &[
            ("TERM", "xterm-256color"),
            ("DEMI_IT_CLIPBOARD_FILE", clipboard.to_str().unwrap()),
            fake.env(),
        ],
    );
    chat(&mut tui, PRIMARY);
    draft(&mut tui, GENERAL_DRAFT);
    open_shelf(&mut tui, Some("General"));
    general_scope(&mut tui, &f.primary, PRIMARY, "General review");
    assert!(tui.shown("Enter open on host") && tui.shown("y copy URL"));

    // Pasted control bytes and a repeat alone are not an activation.
    tui.paste(b"\r\n\x1b[13;1:1u");
    tui.key(REPEAT_ENTER);
    assert!(fake.calls().is_empty());
    tui.send(ENTER_DOWN);
    show(&mut tui, "Opening on host…");
    assert!(
        wait(|| !fake.calls().is_empty()),
        "fake launcher never started"
    );
    fake.assert_exactly_one(&receipt);
    let ids = [(f.primary.as_str(), PRIMARY)];
    frame(
        &tui,
        "120×24 · Enter opens on host; launcher still blocked",
        &ids,
    );
    assert!(!tui.shown(SUCCESS));
    tui.key(b"\x1b[13;1:2u"); // held Enter, without releasing it yet
    tui.paste(b"\r\n\x1b[13;1:1u");
    tui.send(ENTER_UP);
    tui.send(PRESS_ENTER); // even a fresh second press cannot spawn while pending
    show(&mut tui, "Open pending on host");

    // The child has not exited, but the shelf still accepts a review and
    // can return to the exact selection without committing Unpublish.
    open_unpublish(&mut tui, &f.primary, "General review", 1);
    tui.send(ESC);
    tui.wait_for("review cancelled while opener runs", WAIT, |t| {
        !t.shown(REVIEW)
    });
    general_scope(&mut tui, &f.primary, PRIMARY, "General review");
    assert!(!tui.shown(SUCCESS));
    fake.assert_exactly_one(&receipt);
    fake.release();
    show(&mut tui, SUCCESS);
    frame(
        &tui,
        "120×24 · host launcher returned; not proof the browser loaded",
        &ids,
    );
    tui.key(REPEAT_ENTER);
    tui.paste(b"\r\n\x1b[13;1:1u");
    tui.key(ESC);
    chat(&mut tui, PRIMARY);
    show(&mut tui, GENERAL_DRAFT);
    assert!(tui.quit().success());
    fake.assert_exactly_one(&receipt);
    assert_no_clipboard_write(&tui);
    assert_private(&tui, &receipt);
    assert!(fs::read(&clipboard).unwrap() == b"owner clipboard sentinel");
    f.assert_current(&receipt);
}

#[test]
fn ssh_opens_on_host_and_failed_or_unavailable_opener_leaves_copy_to_y() {
    for (rows, cols, configured) in [(28, 54, true), (22, 40, true), (22, 40, false)] {
        let f = Fixture::new();
        let receipt = f.release(&f.primary, "General review");
        let fake = FakeOpener::new(&f.world);
        fake.fail();
        let mut env = vec![
            ("TERM", "xterm-256color"),
            ("SSH_CONNECTION", "192.0.2.9 49152 192.0.2.10 22"),
        ];
        if configured {
            env.push(fake.env());
        }
        let mut tui = TuiPty::spawn(&f.world, rows, cols, &env);
        chat(&mut tui, PRIMARY);
        tui.send(b"\x1b[?5522;0$y"); // unsupported OSC 5522; use the established y fallback
        open_shelf(&mut tui, Some("General"));
        general_scope(&mut tui, &f.primary, PRIMARY, "General review");
        assert!(tui.shown("↵ open") && tui.shown("y copy"));
        tui.send(PRESS_ENTER);
        show(&mut tui, FAILED);
        assert!(!tui.shown(SUCCESS));
        assert_no_clipboard_write(&tui);
        let ids = [(f.primary.as_str(), PRIMARY)];
        frame(
            &tui,
            &format!("{cols}×{rows} · host open failed; y still available"),
            &ids,
        );

        tui.send(b"y");
        show(&mut tui, "Copy sent · unconfirmed");
        tui.key(ESC);
        chat(&mut tui, PRIMARY);
        assert!(tui.quit().success());
        assert_one_clipboard_write(&tui, &receipt);
        assert_private(&tui, &receipt);
        if configured {
            fake.assert_exactly_one(&receipt);
        } else {
            assert!(fake.calls().is_empty());
        }
        f.assert_current(&receipt);
    }
}

#[test]
fn legacy_enter_burst_opens_only_the_selected_nested_receipt() {
    let f = Fixture::new();
    let lead = f.worker(PROJECT, Some(&f.primary));
    let worker = f.worker(WORKER, Some(&lead));
    let nested = f.worker(NESTED, Some(&worker));
    let sibling = f.worker("Bud", Some(&worker));
    let cwd = f.world.row(NESTED)["cwd"].clone();
    assert!(cwd.is_string());
    assert_eq!(f.world.row(PROJECT)["cwd"], cwd);
    assert_eq!(f.world.row("Bud")["cwd"], cwd);
    let root = f.release(&lead, "Atlas review");
    let other = f.release(&sibling, "Bud review");
    let selected = f.release(&nested, "Twig review");
    assert!(selected["url"] != root["url"] && selected["url"] != other["url"]);
    let fake = FakeOpener::new(&f.world);
    fake.hold();
    let mut tui = TuiPty::spawn(&f.world, 24, 120, &[("TERM", "xterm-256color"), fake.env()]);
    chat(&mut tui, PRIMARY);
    open_shelf(&mut tui, Some(PROJECT));
    scope(
        &mut tui,
        &lead,
        &[
            (PROJECT, "Atlas review"),
            ("Bud", "Bud review"),
            (NESTED, "Twig review"),
        ],
    );
    for row in 1..=3 {
        show(&mut tui, &format!("{row}/3 · URL ready"));
        if tui.shown("Selected · Twig review") {
            break;
        }
        tui.send(b"j");
    }
    show(&mut tui, "Selected · Twig review");
    show(&mut tui, &format!("Creator ID: {nested}"));

    // Byte-only terminals encode a held Enter as another CR. Keep the
    // launcher outstanding so the result does not depend on when it exits.
    tui.send(b"\r\r\r\r");
    assert!(wait(|| !fake.calls().is_empty()));
    open_unpublish(&mut tui, &nested, "Twig review", 1);
    tui.send(ESC);
    tui.wait_for(
        "review cancelled on the selected nested receipt",
        WAIT,
        |t| !t.shown(REVIEW) && t.shown("Selected · Twig review"),
    );
    fake.release();
    show(&mut tui, SUCCESS);
    tui.key(ESC);
    chat(&mut tui, PRIMARY);
    assert!(tui.quit().success());
    fake.assert_exactly_one(&selected);
    assert_no_clipboard_write(&tui);
    for receipt in [&root, &other, &selected] {
        assert_private(&tui, receipt);
        f.assert_current(receipt);
    }
}

#[test]
fn enter_cannot_open_an_invalidated_scope_or_a_shelf_without_a_url() {
    let f = Fixture::new();
    let lead = f.worker(PROJECT, Some(&f.primary));
    let child = f.worker(WORKER, Some(&lead));
    f.release(&f.primary, "General review");
    let removed = f.release(&child, "Elm review");
    let fake = FakeOpener::new(&f.world);
    let mut tui = TuiPty::spawn(&f.world, 24, 120, &[("TERM", "xterm-256color"), fake.env()]);
    chat(&mut tui, PRIMARY);
    open_shelf(&mut tui, Some(PROJECT));
    scope(&mut tui, &lead, &[(WORKER, "Elm review")]);

    f.world.check_script_exit(WORKER);
    f.world.ok(&["agent", "remove", WORKER]);
    tui.wait_for(
        "reaped publisher invalidates the painted target",
        WAIT,
        |t| t.shown("Artifact scope changed") && !t.shown("Artifacts · Atlas"),
    );
    tui.send(PRESS_ENTER);
    chat(&mut tui, PRIMARY);
    f.link_and_asset(&removed, 404);
    open_shelf(&mut tui, Some(PROJECT));
    show(&mut tui, "No published artifacts in this subtree");
    tui.key(PRESS_ENTER);
    show(&mut tui, "No published artifacts in this subtree");
    assert!(fake.calls().is_empty());
    assert_no_clipboard_write(&tui);

    // A later explicit refresh+press may open a new, correctly painted
    // target, not the reaped worker or General's unrelated receipt.
    let fresh = f.release(&lead, "Atlas review");
    tui.send(b"\x12");
    scope(&mut tui, &lead, &[(PROJECT, "Atlas review")]);
    tui.send(PRESS_ENTER);
    show(&mut tui, SUCCESS);
    tui.key(ESC);
    chat(&mut tui, PRIMARY);
    assert!(tui.quit().success());
    fake.assert_exactly_one(&fresh);
    assert_private(&tui, &fresh);
    assert_private(&tui, &removed);
    assert_no_clipboard_write(&tui);
}
