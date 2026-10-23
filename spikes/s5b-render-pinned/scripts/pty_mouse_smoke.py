#!/usr/bin/env python3
"""Cross-Unix PTY smoke: isolated.sh python3 scripts/pty_mouse_smoke.py <demo>."""
import fcntl
import os
import pty
import select
import signal
import struct
import sys
import termios
import time

binary = os.path.abspath(sys.argv[1])
pid, fd = pty.fork()
if pid == 0:
    os.execv(binary, [binary, "--tui", "dense"])


def resize(rows, cols):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    os.kill(pid, signal.SIGWINCH)


def drain(seconds):
    buf = b""
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        readable, _, _ = select.select([fd], [], [], 0.05)
        if readable:
            try:
                data = os.read(fd, 65536)
            except OSError:
                break
            if not data:
                break
            buf += data
    return buf


reaped = False
try:
    resize(30, 100)
    before = drain(1)
    assert b"edit" in before and b"seven, now documented" not in before, "initial collapsed frame"
    os.write(fd, b"\x1b[<0;10;6M\x1b[<0;10;6m")
    after = drain(1)
    assert b"seven, now documented" in after, "mouse did not expand edit"
    os.write(fd, b"\r")  # Enter collapses the mouse-focused item.
    collapsed = drain(0.3)
    assert collapsed, "Enter produced no redraw"
    resize(30, 40)
    assert drain(0.3), "resize produced no redraw"
    os.write(fd, b"q")
    final = drain(0.3)
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        waited, status = os.waitpid(pid, os.WNOHANG)
        if waited:
            reaped = True
            break
        time.sleep(0.05)
    assert reaped, "demo failed to exit"
    code = os.waitstatus_to_exitcode(status)
    assert code == 0, f"demo exit {code}"
    assert b"\x1b[?1006h" in before, "SGR mouse capture not enabled"
    assert b"\x1b[?1006l" in final, "SGR mouse capture not restored"
    flags = termios.tcgetattr(fd)[3]
    assert flags & termios.ICANON and flags & termios.ECHO, "raw mode not restored"
    print("PASS: collapsed → mouse expand → Enter redraw → resize; exit=0; mouse/raw restored")
finally:
    if not reaped:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    os.close(fd)
