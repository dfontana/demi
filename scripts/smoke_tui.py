#!/usr/bin/env python3
"""Unix PTY smoke test for paused native TUI startup, input, and crash behavior.

Run after `cargo build --locked`: python3 scripts/smoke_tui.py
Uses disposable SQLite/workspace fixtures and Python's standard library only.
"""
import contextlib
import fcntl
import os
from pathlib import Path
import pty
import re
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
COMMANDS_WITH_PICKER_INSERT = {
    "/cancel", "/direct", "/help", "/quit", "/resume", "/retry", "/root"
}


class Session:
    def __init__(self, db, *options, cwd):
        self.master, self.slave = pty.openpty()
        self.original = termios.tcgetattr(self.slave)
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
        self.output = bytearray()
        self.process = subprocess.Popen(
            [str(BINARY), "--db", str(db), "tui", *options],
            stdin=self.slave, stdout=self.slave, stderr=self.slave,
            cwd=cwd,
            env={**os.environ, "TERM": "xterm-256color"},
        )

    def drain(self):
        while select.select([self.master], [], [], 0)[0]:
            try:
                self.output.extend(os.read(self.master, 65536))
            except OSError:
                break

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

    def plain_output(self):
        return re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", self.output)

    def ready(self):
        self.wait(
            lambda: b"Transcript" in self.output
            and b"PAUSED" in self.output
            and b"EMISSARY" in self.output
            and b"target:Demi" in self.plain_output(),
            "paused emissary frame and visible input target",
        )

    def send(self, text):
        os.write(self.master, text.encode() + b"\r")
        if text in COMMANDS_WITH_PICKER_INSERT:
            # First Enter inserts the selected suggestion; the next submits it.
            os.write(self.master, b"\r")

    def key(self, data):
        os.write(self.master, data)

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


def scalar(db, sql, args=()):
    result = rows(db, sql, args)
    return result[0][0] if result else None


def field(output, name):
    prefix = name + "="
    return next(line[len(prefix):] for line in output.splitlines() if line.startswith(prefix))


def scripted_demo(db):
    result = subprocess.run(
        [str(BINARY), "--db", str(db), "demo"],
        check=True, capture_output=True, text=True, timeout=15,
    )
    return field(result.stdout, "root_id"), field(result.stdout, "child_id")


def claimed_count(db, root):
    return scalar(
        db,
        "SELECT count(*) FROM events WHERE kind='claimed' AND agent_id IN "
        "(SELECT id FROM agents WHERE root_id=?)",
        (root,),
    )


def assert_quiet_while_paused(session, db, root, child, other_root, label):
    before = claimed_count(db, root)
    time.sleep(0.4)
    session.drain()
    assert claimed_count(db, root) == before, f"{label}: selected conversation scheduled while paused"
    assert scalar(db, "SELECT state FROM agents WHERE id=?", (child,)) == "ready"
    assert scalar(db, "SELECT state FROM agents WHERE id=?", (other_root,)) == "ready"


def main():
    with tempfile.TemporaryDirectory(prefix="demi-tui-") as directory:
        cwd = Path(directory)
        db = cwd / "state.sqlite"
        root, child = scripted_demo(db)
        other_root, _other_child = scripted_demo(db)
        with contextlib.closing(sqlite3.connect(db)) as connection:
            # Reuse only deterministic records from the public scripted fixture. The
            # test-only state adjustments make a selected Ready task and another root
            # observable; no production fault command or real workspace is involved.
            connection.execute("UPDATE agents SET name='Demi',state='idle',active_run=NULL WHERE id=?", (root,))
            connection.execute("UPDATE agents SET state='ready',active_run=NULL WHERE id=?", (child,))
            connection.execute("UPDATE agents SET state='ready',active_run=NULL WHERE id=?", (other_root,))
            connection.commit()

        # Opening is paused even with Ready work in the selected tree and another root.
        session = Session(db, cwd=cwd)
        try:
            session.ready()
            assert_quiet_while_paused(session, db, root, child, other_root, "initial open")
            session.send("/direct")
            session.wait(lambda: b"DIRECT" in session.output, "direct-mode toggle")
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (child,)) == "ready"
            session.send("/direct")
            session.wait(lambda: b"Emissary mode restored" in session.output, "emissary-mode restore")
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (child,)) == "ready"

            # Tab changes the visible input target. User input (not startup) activates
            # this conversation; it asks the child for input while the root stays usable.
            session.key(b"\t")
            session.send("ask: Which language?")
            session.wait(
                lambda: rows(db, "SELECT id FROM agents WHERE id=? AND state='waiting_input'", (child,)),
                "child input request",
            )
            session.send("/root")
            session.send("root remains available")
            session.wait(
                lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: root remains available'", (root,)),
                "root reply while child waits",
            )
            session.key(b"\t")
            session.send("Rust")
            session.wait(
                lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: Rust'", (child,)),
                "child reply",
            )

            # Steering is accepted during a live child turn; explicit cancellation
            # then fences it. No slash scheduler primitives are used.
            session.send("task needing steering")
            session.wait(
                lambda: rows(db, "SELECT id FROM agents WHERE id=? AND state='running'", (child,)),
                "child running before steering",
            )
            session.send("/steer add tests")
            session.wait(
                lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='add tests'", (child,)),
                "steering message persisted",
            )
            session.send("/cancel")
            session.wait(
                lambda: rows(db, "SELECT id FROM agents WHERE id=? AND state='cancelled'", (child,)),
                "child cancellation",
            )
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (other_root,)) == "ready"

            session.send("/quit")
            session.stop()
            session.assert_restored()
        finally:
            session.close()

        # Explicit /resume activates a Ready task only after the user asks. Keep the
        # other root Ready to prove the runtime's native policy is conversation-scoped.
        with contextlib.closing(sqlite3.connect(db)) as connection:
            connection.execute("UPDATE agents SET state='ready',active_run=NULL WHERE id=?", (root,))
            connection.commit()
        session = Session(db, cwd=cwd)
        try:
            session.ready()
            assert_quiet_while_paused(session, db, root, root, other_root, "restart before resume")
            claims_before = claimed_count(db, root)
            replies_before = scalar(
                db,
                "SELECT count(*) FROM messages WHERE agent_id=? AND role='assistant'",
                (root,),
            )
            session.send("/resume")
            session.wait(
                lambda: claimed_count(db, root) > claims_before,
                "resume schedules selected conversation",
            )
            session.wait(
                lambda: scalar(
                    db,
                    "SELECT count(*) FROM messages WHERE agent_id=? AND role='assistant'",
                    (root,),
                ) > replies_before,
                "resumed provider reply",
            )
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (other_root,)) == "ready"
            session.wait(
                lambda: rows(db, "SELECT id FROM agents WHERE id=? AND state='idle'", (root,)),
                "completed explicit resume",
            )
            session.send("/quit")
            session.stop()
            session.assert_restored()
        finally:
            session.close()

        # A distinct user message starts a provider turn, then SIGKILL exercises
        # same-version recovery without any automatic replay of its Started call.
        session = Session(db, cwd=cwd)
        try:
            session.ready()
            claims_before = claimed_count(db, root)
            time.sleep(0.35)
            session.drain()
            assert claimed_count(db, root) == claims_before
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (other_root,)) == "ready"
            session.send("crash recovery marker")
            session.wait(
                lambda: rows(db, "SELECT id FROM agents WHERE id=? AND state='running'", (root,))
                and rows(db, "SELECT id FROM invocations WHERE agent_id=? AND state='started'", (root,)),
                "persisted running provider intent",
            )
            session.stop(signal.SIGKILL)
        finally:
            session.close()

        # Same-version reopen classifies the interrupted provider call but does not
        # schedule it. Explicit /resume only activates Ready work; it is not the
        # unfinished DMI-039 Retry/Stop/agent-directed uncertainty UI.
        session = Session(db, cwd=cwd)
        try:
            session.ready()
            session.wait(
                lambda: rows(db, "SELECT id FROM agents WHERE id=? AND state='needs_attention'", (root,)),
                "conservative crash recovery",
            )
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (other_root,)) == "ready"
            assert not rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: crash recovery marker'", (root,))
            invocation_count = scalar(db, "SELECT count(*) FROM invocations WHERE agent_id=?", (root,))
            claim_count = claimed_count(db, root)
            time.sleep(0.4)
            session.drain()
            assert claimed_count(db, root) == claim_count, "reopen replayed an interrupted turn"
            session.send("/resume")
            time.sleep(0.4)
            session.drain()
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (root,)) == "needs_attention"
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (other_root,)) == "ready"
            assert scalar(db, "SELECT count(*) FROM invocations WHERE agent_id=?", (root,)) == invocation_count
            assert claimed_count(db, root) == claim_count
            assert not rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: crash recovery marker'", (root,))
            session.send("/quit")
            session.stop()
            session.assert_restored()
        finally:
            session.close()

        session = Session(db, cwd=cwd)
        try:
            session.ready()
            time.sleep(0.35)
            session.stop(signal.SIGTERM)
            session.assert_restored()
        finally:
            session.close()

    print(
        "PASS: PTY input navigation/targeting, picker-safe /direct and /resume, paused startup, "
        "conversation-only scheduling, steering/cancel, crash reopen without replay, and terminal restoration"
    )


if __name__ == "__main__":
    main()
