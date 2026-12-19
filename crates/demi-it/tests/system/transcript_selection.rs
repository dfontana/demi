//! Real PTY, subprocess, terminal restoration and clipboard receipt.
use std::process::Command;
use unicode_width::UnicodeWidthStr;

use crate::common::{self, WAIT, World};
use crate::pty::{self, TuiPty};

#[test]
fn transcript_drag_pty_child() {
    if let Some(path) = std::env::var_os("DEMI_TRANSCRIPT_CLIPBOARD_FILE") {
        demi_tui::run_pty_child(path.into());
    }
}

#[test]
fn transcript_drag_sgr_pty_copies_without_desktop_and_idle_loop_expires_toast() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
import errno, fcntl, os, pathlib, pty, re, select, signal, struct, sys, termios, time
exe, path, quit_frame = sys.argv[1:]
pid, fd = pty.fork()
if pid == 0:
    os.environ['TERM'] = 'xterm-256color'
    os.environ['DEMI_TRANSCRIPT_CLIPBOARD_FILE'] = path
    os.execv(exe, [exe, '--exact', 'transcript_selection::transcript_drag_pty_child', '--nocapture', '--test-threads=1'])
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 18, 60, 0, 0))
data = bytearray()
def read_for(seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if select.select([fd], [], [], min(.05, max(0, end-time.monotonic())))[0]:
            try: chunk = os.read(fd, 65536)
            except OSError as e:
                if e.errno == errno.EIO: return
                raise
            if not chunk: return
            data.extend(chunk)
def until(predicate, timeout=5):
    end = time.monotonic() + timeout
    while not predicate():
        assert time.monotonic() < end, repr(bytes(data))
        read_for(.03)
try:
    # App chrome can add rows above the transcript. Locate the actual first
    # cell from the cursor placement in this initial paint, not the header.
    first_row = re.compile(rb'\x1b\[(\d+);2H(?:\x1b\[[0-9;]+m)*first wrapword')
    until(lambda: first_row.search(data) is not None)
    row = int(first_row.search(data)[1])
    os.write(fd, f'\x1b[<0;2;{row}M\x1b[<32;60;16M'.encode())
    read_for(.15)
    assert not pathlib.Path(path).exists(), 'copied before release'
    os.write(fd, b'\x1b[<0;60;16m')
    until(lambda: pathlib.Path(path).exists() and b'Copied!' in data)
    assert pathlib.Path(path).read_text() == 'first ' + 'wrapword '*9 + '\nsecond 界e\u0301🙂'
    read_for(.15)
    before = len(data)
    read_for(2.25)
    assert len(data) > before, 'idle event loop did not repaint the expired toast'
    os.write(fd, b'idraft after copy\x1b[27u\x1b[27u q')
    until(lambda: b'Quit Demi?' in data and b'quit TUI' in data)
    pathlib.Path(quit_frame).write_bytes(data)
    os.write(fd, b'q')
    end = time.monotonic() + 5
    while True:
        read_for(.03)
        done, status = os.waitpid(pid, os.WNOHANG)
        if done:
            assert os.waitstatus_to_exitcode(status) == 0, repr(bytes(data))
            pid = None
            break
        assert time.monotonic() < end, 'child did not quit: ' + repr(bytes(data))
    assert b'\x1b[?1049l' in data, 'terminal was not restored'
finally:
    if pid is not None:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    os.close(fd)
"#;
    let quit_frame = dir.path().join("quit-frame");
    let output = Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(std::env::current_exe().unwrap())
        .arg(dir.path().join("clipboard"))
        .arg(&quit_frame)
        .output()
        .expect("Python 3 standard-library PTY support");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Quit chrome styles the shortcut independently from its label. Assert
    // the terminal cells before confirmation, not contiguous escape bytes.
    let mut terminal = vt100::Parser::new(
        std::num::NonZeroU16::new(18).unwrap(),
        std::num::NonZeroU16::new(60).unwrap(),
        0,
    );
    terminal.process(&std::fs::read(&quit_frame).unwrap());
    let screen = terminal.screen().contents();
    assert!(screen.contains("Quit Demi?"), "{screen}");
    assert!(screen.contains("Unsaved drafts (1): agent-a"), "{screen}");
    assert!(
        screen.lines().last().unwrap().starts_with("q quit TUI"),
        "{screen}"
    );
}

const OWNER_DRAFT: &str = "owner draft";
const EDITED_DRAFT: &str = "owner typed pasted draft";
const DRAFT_CARET_PREFIX: &str = "owner ";
const EDITED_CARET_PREFIX: &str = "owner typed pasted ";

fn insert_cursor_at(terminal: &TuiPty, text: &str, column: usize) -> bool {
    if !terminal.footer().contains("INSERT") {
        return false;
    }
    let Some((row, x)) = terminal.cursor_cell() else {
        return false;
    };
    x as usize == column
        && terminal
            .screen_rows()
            .get(row as usize)
            .is_some_and(|line| line.trim_end() == text)
}

fn enter_draft_at_owner_boundary(terminal: &mut TuiPty) -> (u16, u16) {
    terminal.key(pty::ESC);
    terminal.key(b"i");
    terminal.wait_for("composer in Insert", WAIT, |t| {
        t.footer().contains("INSERT")
    });
    terminal.paste(OWNER_DRAFT.as_bytes());
    let mut left = Vec::new();
    for _ in 0..OWNER_DRAFT.len() - DRAFT_CARET_PREFIX.len() {
        left.extend_from_slice(&[0x1b, b'[', b'D']);
    }
    terminal.send(&left);
    terminal.wait_for("exact draft and nonterminal insertion cursor", WAIT, |t| {
        insert_cursor_at(t, OWNER_DRAFT, DRAFT_CARET_PREFIX.len())
    });
    terminal.cursor_cell().expect("Insert cursor is visible")
}

fn marker_cell(terminal: &TuiPty, marker: &str) -> (usize, String, u16, u16) {
    let (row, line) = terminal
        .screen_rows()
        .into_iter()
        .enumerate()
        .find(|(_, line)| line.contains(marker))
        .unwrap_or_else(|| {
            panic!(
                "transcript marker {marker:?} is not visible: {}",
                terminal.screen()
            )
        });
    let byte = line.find(marker).unwrap();
    let x = UnicodeWidthStr::width(&line[..byte]) as u16 + 1;
    (row, line, x, row as u16 + 1)
}

fn addressed_to(terminal: &TuiPty, target: &str) -> bool {
    terminal.screen_rows().iter().any(|row| {
        row.strip_prefix("To ")
            .and_then(|header| header.split_whitespace().next())
            == Some(target)
    })
}

fn selected_desk_row(terminal: &TuiPty, target: &str) -> bool {
    terminal
        .screen_rows()
        .iter()
        .any(|row| row.trim_start().starts_with('›') && row.contains(target))
}

#[test]
fn transcript_selection_keeps_general_insert_focus_on_the_first_drag_frame() {
    const ROWS: u16 = 24;
    const COLS: u16 = 120;
    const PROMPT: &str = "seed General transcript";
    const REPLY: &str = "The General transcript marker is visible in history.";
    const MARKER: &str = "transcript marker";
    const FINAL_REPLY: &str = "General received the edited draft.";

    let world = World::sandbox();
    world.expect_case(
        "director",
        vec![
            common::pi_text_exchange(PROMPT, REPLY),
            common::pi_text_exchange(EDITED_DRAFT, FINAL_REPLY),
        ],
    );
    let clipboard = world.path("transcript-copy.txt");
    let clipboard_path = clipboard.to_str().unwrap();
    let mut terminal = TuiPty::spawn(
        &world,
        ROWS,
        COLS,
        &[
            ("TERM", "xterm-256color"),
            ("DEMI_IT_CLIPBOARD_FILE", clipboard_path),
        ],
    );
    terminal.wait_for("General chat is addressed", WAIT, |t| {
        t.screen_rows()
            .iter()
            .any(|row| row.starts_with("To director"))
    });
    terminal.send(format!("i{PROMPT}\r").as_bytes());
    terminal.wait_for("scripted General reply in transcript", WAIT, |t| {
        t.shown(REPLY)
    });
    world.idle("director");

    // Enter Insert at a nontrivial cursor location and retain an unsent draft.
    let cursor_before = enter_draft_at_owner_boundary(&mut terminal);
    assert_eq!(cursor_before.1, DRAFT_CARET_PREFIX.len() as u16);

    // SGR mouse coordinates are one-based. Stop on the first moved Drag frame:
    // on a regression, the assertion below fails before release can copy text.
    let (row_index, line, x_start, y) = marker_cell(&terminal, MARKER);
    let x_end = x_start + UnicodeWidthStr::width(MARKER) as u16 - 1;
    terminal.send(format!("\x1b[<0;{x_start};{y}M").as_bytes());
    terminal.send(format!("\x1b[<32;{x_end};{y}M").as_bytes());
    terminal.wait_for("transcript selection highlight painted", WAIT, |t| {
        t.selected_text(row_index, &line, MARKER)
    });

    let cursor_after = terminal.cursor_cell();
    let footer_after = terminal.footer();
    assert!(
        cursor_after == Some(cursor_before) && footer_after.contains("INSERT"),
        "transcript drag lost the General composer focus before mouse release; \
         PTY dimensions {COLS}x{ROWS} (columns x rows), cursor {cursor_before:?} -> \
         {cursor_after:?}, footer {footer_after:?}, selected cells highlighted=true\n{}",
        terminal.screen()
    );
    assert!(
        !clipboard.exists(),
        "selection must not copy before release"
    );

    let output_before_release = terminal.output().len();
    terminal.send(format!("\x1b[<0;{x_end};{y}m").as_bytes());
    terminal.wait_for("release copied and repainted success toast", WAIT, |t| {
        t.output().len() > output_before_release
            && clipboard.is_file()
            && t.shown("Copied!")
            && insert_cursor_at(t, OWNER_DRAFT, DRAFT_CARET_PREFIX.len())
    });
    assert_eq!(std::fs::read_to_string(&clipboard).unwrap(), MARKER);
    assert_eq!(terminal.cursor_cell(), Some(cursor_before));

    terminal.send(b"typed ");
    terminal.paste(b"pasted ");
    terminal.wait_for("typed and pasted draft stays in Insert", WAIT, |t| {
        insert_cursor_at(t, EDITED_DRAFT, EDITED_CARET_PREFIX.len())
    });
    terminal.send(b"\r");
    terminal.wait_for("edited draft reaches General's scripted Pi", WAIT, |t| {
        addressed_to(t, "director") && t.shown(FINAL_REPLY)
    });
    world.idle("director");
    terminal.quit();
}

#[test]
fn narrow_worker_transcript_selection_keeps_insert_through_outside_release() {
    const ROWS: u16 = 28;
    const COLS: u16 = 54;
    const TASK: &str = "seed narrow worker transcript";
    const REPLY: &str = "Worker transcript: NARROW-MARKER stays readable.";
    const MARKER: &str = "NARROW-MARKER";
    const FINAL_REPLY: &str = "The worker received the edited draft.";
    const WORKER: &str = "narrow-worker";

    let mut world = World::sandbox();
    world.expect_case(
        "worker",
        vec![
            common::pi_text_exchange(TASK, REPLY),
            common::pi_text_exchange(EDITED_DRAFT, FINAL_REPLY),
        ],
    );
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = common::ensure_director(&mut owner);
    let mut director_client = world.agent_client(&director);
    let worker_id = director_client.id(
        "agents.spawn",
        serde_json::json!({
            "role":"worker",
            "cwd":world.path("work"),
            "name":WORKER
        }),
    );
    assert_eq!(world.row(WORKER)["id"], worker_id);
    world.idle(WORKER);
    let take = owner.ok(
        "project.takeQuiet",
        serde_json::json!({
            "leadId":worker_id, "directorId":director, "expectedRevision":0,
            "operationId":"01M9TH7A28JVDZ30P89K9R8001", "expectedOpenRequestId":null
        }),
    );
    assert_eq!(take["disposition"]["status"], "applied");

    let clipboard = world.path("worker-transcript-copy.txt");
    let clipboard_path = clipboard.to_str().unwrap();
    let mut terminal = TuiPty::spawn(
        &world,
        ROWS,
        COLS,
        &[
            ("TERM", "xterm-256color"),
            ("DEMI_IT_CLIPBOARD_FILE", clipboard_path),
        ],
    );
    terminal.wait_for("General chat before choosing worker", WAIT, |t| {
        addressed_to(t, "director")
    });
    terminal.send(b" w");
    terminal.wait_for("Project Desk lists the worker", WAIT, |t| {
        t.shown("Project desk") && t.shown(WORKER)
    });
    for _ in 0..5 {
        if selected_desk_row(&terminal, WORKER) {
            break;
        }
        terminal.key(b"\x1b[B");
    }
    assert!(
        selected_desk_row(&terminal, WORKER),
        "{}",
        terminal.screen()
    );
    terminal.key(b"\r");
    terminal.wait_for("worker Overview and selected lead chat", WAIT, |t| {
        t.shown("narrow-worker / Overview") && t.shown("› narrow-worker · lead chat")
    });
    terminal.key(b"\r");
    terminal.wait_for("exact worker chat is addressed", WAIT, |t| {
        addressed_to(t, WORKER)
    });
    terminal.send(format!("i{TASK}\r").as_bytes());
    terminal.wait_for("narrow worker transcript marker", WAIT, |t| t.shown(MARKER));
    world.idle(WORKER);

    let cursor_before = enter_draft_at_owner_boundary(&mut terminal);
    assert_eq!(cursor_before.1, DRAFT_CARET_PREFIX.len() as u16);
    let (row, line, x_start, y) = marker_cell(&terminal, MARKER);
    let x_end = x_start + UnicodeWidthStr::width(MARKER) as u16 - 1;
    terminal.send(format!("\x1b[<0;{x_start};{y}M").as_bytes());
    terminal.send(format!("\x1b[<32;{x_end};{y}M").as_bytes());
    terminal.wait_for("narrow worker selection highlighted", WAIT, |t| {
        t.selected_text(row, &line, MARKER)
    });
    assert!(
        Some(cursor_before) == terminal.cursor_cell()
            && insert_cursor_at(&terminal, OWNER_DRAFT, DRAFT_CARET_PREFIX.len()),
        "first worker Drag changed focus at {COLS}x{ROWS}; cursor {cursor_before:?} -> {:?}, footer {:?}\n{}",
        terminal.cursor_cell(),
        terminal.footer(),
        terminal.screen()
    );

    // Cross the painted Directors navigation control without opening its chooser.
    let (nav_row, nav_line) = terminal
        .screen_rows()
        .into_iter()
        .enumerate()
        .find(|(_, line)| line.contains("director ▾"))
        .expect("painted Root control names the director");
    let nav_start = nav_line.find("director ▾").unwrap();
    let nav_x = UnicodeWidthStr::width(&nav_line[..nav_start]) as u16 + 1;
    let nav_y = nav_row as u16 + 1;
    let before_nav_drag = terminal.output().len();
    terminal.send(format!("\x1b[<32;{nav_x};{nav_y}M").as_bytes());
    terminal.wait_for(
        "drag passes over Directors control without opening it",
        WAIT,
        |t| {
            t.output().len() > before_nav_drag
                && addressed_to(t, WORKER)
                && !t.shown("Project desk")
                && !t.shown("Directors ·")
                && insert_cursor_at(t, OWNER_DRAFT, DRAFT_CARET_PREFIX.len())
                && t.selected_text(row, &line, "Worker transcript: ")
        },
    );

    // Continue the same selection through the composer and release outside
    // the transcript; the outside release must not click the composer.
    let composer_row = terminal
        .screen_rows()
        .iter()
        .position(|row| row.trim_end() == OWNER_DRAFT)
        .expect("draft is visible on the narrow composer row");
    let outside_x = 2;
    let outside_y = composer_row as u16 + 1;
    assert!(outside_y > y, "release point is below the transcript");
    assert!(!clipboard.exists(), "selection must wait for release");

    let before_outside_drag = terminal.output().len();
    terminal.send(format!("\x1b[<32;{outside_x};{outside_y}M").as_bytes());
    terminal.wait_for(
        "cross-control drag retains Insert and highlight",
        WAIT,
        |t| {
            t.output().len() > before_outside_drag
                && insert_cursor_at(t, OWNER_DRAFT, DRAFT_CARET_PREFIX.len())
                && t.selected_text(row, &line, "NARROW-MARKER stays readable.")
        },
    );
    let before_outside_release = terminal.output().len();
    terminal.send(format!("\x1b[<0;{outside_x};{outside_y}m").as_bytes());
    terminal.wait_for("outside release copied and repainted toast", WAIT, |t| {
        t.output().len() > before_outside_release
            && clipboard.is_file()
            && t.shown("Copied!")
            && insert_cursor_at(t, OWNER_DRAFT, DRAFT_CARET_PREFIX.len())
    });
    assert_eq!(
        std::fs::read_to_string(&clipboard).unwrap(),
        "NARROW-MARKER stays readable."
    );
    assert_eq!(terminal.cursor_cell(), Some(cursor_before));

    terminal.send(b"typed ");
    terminal.paste(b"pasted ");
    terminal.wait_for("narrow worker draft remains editable", WAIT, |t| {
        insert_cursor_at(t, EDITED_DRAFT, EDITED_CARET_PREFIX.len())
    });
    terminal.send(b"\r");
    terminal.wait_for(
        "edited draft reaches exact worker's scripted Pi",
        WAIT,
        |t| addressed_to(t, WORKER) && t.shown(FINAL_REPLY),
    );
    world.idle(WORKER);
    terminal.quit();
}
