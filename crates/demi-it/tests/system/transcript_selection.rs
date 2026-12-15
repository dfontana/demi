//! Real PTY, subprocess, terminal restoration and clipboard receipt.
use std::process::Command;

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
