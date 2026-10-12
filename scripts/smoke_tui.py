#!/usr/bin/env python3
"""Unix PTY smoke test: real input, SIGKILL/recovery, and terminal restoration.

Run after `cargo build --locked`: python3 scripts/smoke_tui.py
Uses only Python's standard library; never opens your real terminal or database.
"""
import contextlib
import fcntl
import os
from pathlib import Path
import pty
import select
import signal
import sqlite3
import struct
import subprocess
import sys
import tempfile
import termios
import time

BINARY = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/demi").resolve()


class Session:
    def __init__(self, db):
        self.master, self.slave = pty.openpty()
        self.original = termios.tcgetattr(self.slave)
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
        self.output = bytearray()
        self.process = subprocess.Popen(
            [str(BINARY), "--db", str(db), "tui"],
            stdin=self.slave, stdout=self.slave, stderr=self.slave,
            env={**os.environ, "TERM": "xterm-256color"},
        )

    def drain(self):
        while select.select([self.master], [], [], 0)[0]:
            self.output.extend(os.read(self.master, 65536))

    def wait(self, predicate, label):
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline:
            self.drain()
            result = predicate()
            if result:
                return result
            if self.process.poll() is not None:
                raise AssertionError(f"TUI exited waiting for {label}: {self.output[-2000:]!r}")
            time.sleep(0.01)
        raise AssertionError(f"timeout: {label}; terminal: {self.output[-2000:]!r}")

    def ready(self):
        self.wait(lambda: b"Transcript" in self.output, "initial frame")

    def send(self, text):
        os.write(self.master, text.encode() + b"\r")

    def stop(self, sig=None):
        if sig:
            self.process.send_signal(sig)
        self.wait(lambda: self.process.poll() is not None, "process exit")
        self.drain()

    def assert_restored(self):
        assert self.process.returncode == 0, self.output[-2000:]
        assert termios.tcgetattr(self.slave) == self.original, "terminal settings not restored"
        assert b"\x1b[?1049l" in self.output, "alternate screen not restored"

    def close(self):
        if self.process.poll() is None:
            self.process.kill()
            self.process.wait()
        os.close(self.master)
        os.close(self.slave)


def rows(db, sql, args=()):
    if not db.exists():
        return []
    try:
        with contextlib.closing(sqlite3.connect(db)) as connection:
            return connection.execute(sql, args).fetchall()
    except sqlite3.OperationalError:
        return []


def main():
    with tempfile.TemporaryDirectory(prefix="demi-tui-") as directory:
        db = Path(directory) / "state.sqlite"
        session = Session(db)
        try:
            session.ready()
            root = rows(db, "SELECT id FROM agents WHERE parent_id IS NULL")[0][0]
            session.send("/spawn worker ask: Which language?")
            session.wait(lambda: rows(db, "SELECT id FROM agents WHERE state='waiting_input'"), "child input request")
            child = rows(db, "SELECT id FROM agents WHERE parent_id=?", (root,))[0][0]
            session.send("/root")
            session.send("root remains available")
            session.wait(lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: root remains available'", (root,)), "root reply during child wait")
            os.write(session.master, b"\t")
            session.send("Rust")
            session.wait(lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: Rust'", (child,)), "child reply")
            session.send("/steer add tests")
            session.wait(lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: add tests'", (child,)), "steered reply")
            session.send("/cancel")
            session.wait(lambda: rows(db, "SELECT id FROM agents WHERE id=? AND state='cancelled'", (child,)), "child cancellation")
            session.send("/root")
            session.send("/code implement typed work")
            session.wait(lambda: rows(db, "SELECT id FROM events WHERE agent_id=? AND kind='delegation_wait'", (root,)), "typed coding delegation")
            delegation = rows(db, "SELECT id FROM events WHERE agent_id=? AND kind='delegation_wait' ORDER BY id DESC LIMIT 1", (root,))[0][0]
            session.wait(lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: implement typed work'", (root,)), "root continuation after delegated child")
            child_done = rows(db, "SELECT MIN(e.id) FROM events e JOIN agents a ON a.id=e.agent_id WHERE a.parent_id=? AND e.id>? AND e.kind='finished'", (root, delegation))[0][0]
            root_claim = rows(db, "SELECT MIN(id) FROM events WHERE agent_id=? AND id>? AND kind='claimed'", (root, delegation))[0][0]
            assert child_done is not None and root_claim is not None and child_done < root_claim, "root worked before coding delegation"
            session.send("crash recovery marker")
            session.wait(lambda: rows(db, "SELECT id FROM agents WHERE id=? AND state='running'", (root,)), "persisted running intent")
            session.stop(signal.SIGKILL)
        finally:
            session.close()

        session = Session(db)
        try:
            session.ready()
            session.wait(lambda: rows(db, "SELECT id FROM agents WHERE id=? AND state='needs_attention'", (root,)), "conservative crash recovery")
            assert not rows(db, "SELECT id FROM messages WHERE content='Echo: crash recovery marker'")
            session.send("/retry")
            session.wait(lambda: rows(db, "SELECT id FROM messages WHERE content='Echo: crash recovery marker'"), "explicit retry")
            session.send("/quit")
            session.stop()
            session.assert_restored()
        finally:
            session.close()

        session = Session(db)
        try:
            session.ready()
            session.stop(signal.SIGTERM)
            session.assert_restored()
        finally:
            session.close()
    print("PASS: PTY navigation, typed coding delegation, input request/reply, steering, cancellation, SIGKILL recovery, retry, quit and SIGTERM restoration")


if __name__ == "__main__":
    main()
