use super::*;
use crossterm::event::MouseButton::Left;
use demi_render::model::{Item, ItemBody, Tool, ToolKind, ToolOut, ToolStatus};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Default)]
struct FakeClipboard {
    copied: Rc<RefCell<Vec<String>>>,
    fail: bool,
}
impl TextClipboard for FakeClipboard {
    fn set_text(&mut self, text: String) -> Result<(), String> {
        if self.fail {
            return Err("no display".into());
        }
        self.copied.borrow_mut().push(text);
        Ok(())
    }
}
fn fixture(body: ItemBody) -> (App, FakeClipboard) {
    let clipboard = FakeClipboard::default();
    let mut app = app();
    app.focus = Focus::Transcript;
    app.clipboard = Box::new(clipboard.clone());
    app.transcript.view = TranscriptView::new(vec![Item {
        id: 0,
        rev: 0,
        body,
    }]);
    (app, clipboard)
}
fn text_fixture(text: &str) -> (App, FakeClipboard) {
    fixture(ItemBody::User(text.to_owned()))
}
fn position(app: &App, row: usize, column: usize) -> (u16, u16) {
    (
        app.hit_rects.transcript_inner.x + column as u16,
        app.hit_rects.transcript_inner.y + row as u16,
    )
}
fn press(app: &mut App, row: usize, column: usize) {
    let (x, y) = position(app, row, column);
    app.mouse(MouseEventKind::Down(Left), x, y);
}
fn release(app: &mut App, row: usize, column: usize, now: Instant) {
    let (x, y) = position(app, row, column);
    assert!(app.drag_mouse(MouseEventKind::Up(Left), x, y, now));
}

#[test]
fn drag_copies_on_release_in_both_directions_and_toast_expires_at_two_seconds() {
    let text = "alpha beta gamma delta ".repeat(4) + "\n\nnext 界e\u{301}👩‍💻";
    for width in [60, 120] {
        for reverse in [false, true] {
            let (mut app, clipboard) = text_fixture(&text);
            let initial = screen(&mut app, width, 20);
            let rows: Vec<_> = app.transcript.view.visible_copy_rows(100).collect();
            let end = (
                rows.len() - 1,
                rows.last().unwrap().cells.last().unwrap().columns.start,
            );
            let (start, end) = if reverse {
                (end, (0, 0))
            } else {
                ((0, 0), end)
            };
            press(&mut app, start.0, start.1);
            let (x, y) = position(&app, end.0, end.1);
            app.mouse(MouseEventKind::Drag(Left), x, y);
            assert!(
                clipboard.copied.borrow().is_empty(),
                "no copy before release"
            );
            screen(&mut app, width, 20); // highlighted redraw must not reflow or invalidate
            let now = Instant::now();
            release(&mut app, end.0, end.1, now);
            assert_eq!(&*clipboard.copied.borrow(), std::slice::from_ref(&text));
            assert!(app.transcript_drag.is_none());
            let inner = app.hit_rects.transcript_inner;
            let rendered = screen(&mut app, width, 20);
            let row = rendered.lines().nth(inner.y as usize).unwrap();
            assert_eq!(
                row.chars()
                    .skip(inner.right() as usize - 7)
                    .take(7)
                    .collect::<String>(),
                "Copied!"
            );
            assert!(!app.expire_copy_toast(now + Duration::from_millis(1999)));
            assert!(app.expire_copy_toast(now + Duration::from_secs(2)));
            assert!(!app.expire_copy_toast(now + Duration::from_secs(3)));
            assert_eq!(screen(&mut app, width, 20), initial);
        }
    }
}

#[test]
fn unicode_endpoint_cells_copy_whole_graphemes_without_ctrl_c() {
    let (mut app, clipboard) = text_fixture("A界e\u{301}👩‍💻Z");
    screen(&mut app, 60, 15);
    press(&mut app, 0, 2); // second cell of 界
    app.key(KeyEvent::new_with_kind(
        CrosstermKeyCode::Char('x'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    ));
    assert!(
        app.transcript_drag.is_some(),
        "ignored keyboard releases cannot cancel selection"
    );
    release(&mut app, 0, 5, Instant::now()); // second cell of emoji
    assert_eq!(&*clipboard.copied.borrow(), &["界e\u{301}👩‍💻"]);
    app.copied_until = None;
    press(&mut app, 0, 5);
    release(&mut app, 0, 2, Instant::now());
    assert_eq!(clipboard.copied.borrow().last().unwrap(), "界e\u{301}👩‍💻");
}

#[test]
fn edge_drags_clamp_but_gutters_and_padding_do_not_start_selection() {
    let (mut app, clipboard) = text_fixture("first\nsecond");
    screen(&mut app, 60, 15);
    let rect = app.hit_rects.transcript_inner;
    app.mouse(MouseEventKind::Down(Left), rect.x - 1, rect.y);
    app.mouse(MouseEventKind::Up(Left), rect.right(), rect.bottom());
    assert!(clipboard.copied.borrow().is_empty());
    press(&mut app, 0, 40); // blank terminal fill is not text
    app.mouse(MouseEventKind::Up(Left), 0, 0);
    assert!(clipboard.copied.borrow().is_empty());
    press(&mut app, 0, 0);
    app.mouse(MouseEventKind::Drag(Left), u16::MAX, u16::MAX);
    app.mouse(MouseEventKind::Up(Left), u16::MAX, u16::MAX);
    assert_eq!(&*clipboard.copied.borrow(), &["first\nsecond"]);
    assert_eq!(
        app.focus,
        Focus::Transcript,
        "release cannot click the input/tree"
    );
    app.copied_until = None;
    press(&mut app, 1, 5);
    app.mouse(MouseEventKind::Drag(Left), 0, 0);
    app.mouse(MouseEventKind::Up(Left), 0, 0);
    assert_eq!(clipboard.copied.borrow().last().unwrap(), "first\nsecond");
}

#[test]
fn click_toggles_tools_but_drag_does_not_and_expanded_output_has_no_gutters() {
    let (mut app, clipboard) = fixture(ItemBody::Tool(Tool {
        name: "bash".into(),
        kind: ToolKind::Execute,
        params: "cmd".into(),
        status: ToolStatus::Done,
        summary: None,
        output: vec![ToolOut::Text("first output\nsecond output".into())],
    }));
    app.transcript.agent = app.selected.clone();
    app.chat.all_activity = true;
    screen(&mut app, 60, 16);
    press(&mut app, 0, 3);
    assert!(!app.transcript.view.expanded.contains(&0));
    release(&mut app, 0, 3, Instant::now());
    assert!(app.transcript.view.expanded.contains(&0));
    assert!(clipboard.copied.borrow().is_empty());
    screen(&mut app, 60, 16);
    press(&mut app, 1, 4);
    release(&mut app, 2, 16, Instant::now());
    assert_eq!(
        &*clipboard.copied.borrow(),
        &["first output\nsecond output"]
    );
    assert!(
        app.transcript.view.expanded.contains(&0),
        "drag must not collapse its source"
    );
}

#[test]
fn reviewed_table_drag_copies_logical_cell_without_border_highlighting() {
    let (mut app, clipboard) = fixture(ItemBody::Assistant(
        "| head |\n| --- |\n| alpha beta gamma delta |".into(),
    ));
    let mut terminal = Terminal::new(TestBackend::new(14, 20)).unwrap();
    terminal.draw(|f| app.draw_transcript(f, f.area())).unwrap();
    let plain: Vec<String> = app
        .transcript
        .view
        .visible(20)
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    let start = plain.iter().position(|s| s.contains("alpha")).unwrap();
    let end = plain.iter().rposition(|s| s.contains("delta")).unwrap();
    press(&mut app, start, 2);
    let (x, y) = position(&app, end, 6);
    app.mouse(MouseEventKind::Drag(Left), x, y);
    terminal.draw(|f| app.draw_transcript(f, f.area())).unwrap();
    let rect = app.hit_rects.transcript_inner;
    assert!(
        !terminal.backend().buffer()[(rect.x, rect.y + start as u16)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    assert!(
        terminal.backend().buffer()[(rect.x + 2, rect.y + start as u16)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    release(&mut app, end, 6, Instant::now());
    assert_eq!(&*clipboard.copied.borrow(), &["alpha beta gamma delta"]);
}

#[test]
fn clipboard_failure_is_nonfatal_and_never_shows_success() {
    let (mut app, _) = text_fixture("hello world");
    app.clipboard = Box::new(FakeClipboard {
        fail: true,
        ..FakeClipboard::default()
    });
    screen(&mut app, 60, 15);
    press(&mut app, 0, 0);
    release(&mut app, 0, 4, Instant::now());
    assert_eq!(app.notice_text(), "Clipboard unavailable: no display");
    assert!(app.copied_until.is_none());
    assert!(!screen(&mut app, 60, 15).contains("Copied!"));
    app.key(key('i'));
    app.paste("draft still works");
    assert_eq!(app.editor.text(), "draft still works");
}

#[test]
fn modal_navigation_scroll_reflow_and_stream_changes_cancel_pending_drags() {
    for change in 0..7 {
        let (mut app, clipboard) = text_fixture("hello world\nsecond");
        screen(&mut app, 60, 15);
        press(&mut app, 0, 0);
        match change {
            0 => {
                app.key(key('?'));
            }
            1 => {
                app.transcript.view.scroll = 1;
            }
            2 => {
                screen(&mut app, 50, 15);
            }
            3 => {
                app.transcript.view.items[0].body = ItemBody::User("changed".into());
                app.transcript.view.items[0].rev += 1;
                screen(&mut app, 60, 15);
            }
            4 => {
                app.paste("irrelevant");
            }
            5 => {
                app.selected = Some("agent-b".into());
            }
            _ => {
                app.mouse(
                    MouseEventKind::ScrollUp,
                    app.hit_rects.transcript_inner.x,
                    app.hit_rects.transcript_inner.y,
                );
            }
        }
        let (x, y) = position(&app, 0, 4);
        app.mouse(MouseEventKind::Up(Left), x, y);
        assert!(clipboard.copied.borrow().is_empty(), "change {change}");
        assert!(app.transcript_drag.is_none());
    }
}

struct FileClipboard(PathBuf);
impl TextClipboard for FileClipboard {
    fn set_text(&mut self, text: String) -> Result<(), String> {
        std::fs::write(&self.0, text).map_err(|e| e.to_string())
    }
}

/// Invoked only by the PTY parent; ordinary unit runs never touch a desktop clipboard.
#[test]
fn transcript_drag_pty_child() {
    let Some(path) = std::env::var_os("DEMI_TRANSCRIPT_CLIPBOARD_FILE") else {
        return;
    };
    let text = format!("first {}\nsecond 界e\u{301}🙂", "wrapword ".repeat(9));
    let (mut app, _) = text_fixture(&text);
    app.clipboard = Box::new(FileClipboard(path.into()));
    app.transcript.agent = app.selected.clone();
    app.transcript.hydration = Hydration::Ready(None);
    app.link.state = Link::Up;
    let (events, _rx) = mpsc::channel();
    let worker = Worker::start(FakeHost {
        events,
        subscribe_gate: None,
        send_gate: Default::default(),
        send_error: None,
    })
    .unwrap();
    let guard = TerminalGuard::enter().unwrap();
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout())).unwrap();
    app.event_loop(&mut terminal, &worker, graphics::LateReply::default())
        .unwrap();
    drop(guard);
    assert_eq!(app.editor.text(), "draft after copy");
}

#[test]
fn transcript_drag_sgr_pty_copies_without_desktop_and_idle_loop_expires_toast() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
import errno, fcntl, os, pathlib, pty, select, signal, struct, sys, termios, time
exe, path = sys.argv[1:]
pid, fd = pty.fork()
if pid == 0:
    os.environ['TERM'] = 'xterm-256color'
    os.environ['DEMI_TRANSCRIPT_CLIPBOARD_FILE'] = path
    os.execv(exe, [exe, '--exact', 'app::regressions::transcript_selection::transcript_drag_pty_child', '--nocapture', '--test-threads=1'])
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
    until(lambda: b'wrapword' in data)
    os.write(fd, b'\x1b[<0;2;4M\x1b[<32;60;16M')
    read_for(.15)
    assert not pathlib.Path(path).exists(), 'copied before release'
    os.write(fd, b'\x1b[<0;60;16m')
    until(lambda: pathlib.Path(path).exists() and b'Copied!' in data)
    assert pathlib.Path(path).read_text() == 'first ' + 'wrapword '*9 + '\nsecond 界e\u0301🙂'
    read_for(.15)
    before = len(data)
    read_for(2.25)
    assert len(data) > before, 'idle event loop did not repaint the expired toast'
    os.write(fd, b'idraft after copy')
    read_for(.1)
    os.write(fd, b'\x1b')
    read_for(.1)
    os.write(fd, b'\x1b')
    read_for(.1)
    os.write(fd, b'q')
    until(lambda: b'Esc Cancel' in data)
    os.write(fd, b'\x1b[113;1:3uq')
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
    let output = Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(std::env::current_exe().unwrap())
        .arg(dir.path().join("clipboard"))
        .output()
        .expect("Python 3 standard-library PTY support");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
