#!/usr/bin/env python3
"""Unix PTY smoke test: real input, SIGKILL/recovery, and terminal restoration.

Run after `cargo build --locked`: python3 scripts/smoke_tui.py
Uses only Python's standard library; never opens your real terminal or database.
"""
import contextlib
import fcntl
import json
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
    def __init__(self, db, *options):
        self.master, self.slave = pty.openpty()
        self.original = termios.tcgetattr(self.slave)
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
        self.output = bytearray()
        self.process = subprocess.Popen(
            [str(BINARY), "--db", str(db), "tui", *options],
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
        # Exercise the actual CLI -> registered host -> terminal path, without a
        # provider endpoint override or fixture-only production flag. Scripted
        # turns never propose reads; Rust offline fixtures test exact read pairs.
        if sys.platform == "linux":
            workspace = Path(directory) / "workspace"
            workspace.mkdir()
            registration = subprocess.run(
                [str(BINARY), "--db", str(db), "register-workspace", str(workspace), "--confirm"],
                check=True, capture_output=True, text=True, timeout=8,
            )
            scope = json.loads(registration.stdout)["scope"]
            subprocess.run(
                [str(BINARY), "--db", str(db), "grant-workspace", root, scope, "--confirm"],
                check=True, capture_output=True, timeout=8,
            )
            grants = rows(db, "SELECT agent_id,scope,epoch FROM workspace_grants ORDER BY agent_id")
            session = Session(db, "--read-workspace", scope)
            try:
                session.ready()
                session.send("explicit read host remains scripted")
                session.wait(lambda: rows(db, "SELECT id FROM messages WHERE content='Echo: explicit read host remains scripted'"), "opt-in scripted reply")
                session.send("/quit")
                session.stop()
                session.assert_restored()
            finally:
                session.close()
            assert rows(db, "SELECT agent_id,scope,epoch FROM workspace_grants ORDER BY agent_id") == grants
            # Product Write selection installs only the inert proposal route. Exercise
            # Write-only and identical-scope Read+Write terminal startup/restoration;
            # projected proposals/real dispatch are covered by offline Rust fixtures.
            subprocess.run(
                [str(BINARY), "--db", str(db), "grant-write-workspace", root, scope, "--confirm"],
                check=True, capture_output=True, timeout=8,
            )
            effect_grants = rows(db, "SELECT agent_id,kind,scope,epoch FROM effect_grants ORDER BY agent_id,kind")
            for options, marker in [
                (("--write-workspace", scope), "explicit write-only remains scripted"),
                (("--read-workspace", scope, "--write-workspace", scope), "explicit read-write remains scripted"),
            ]:
                session = Session(db, *options)
                try:
                    session.ready()
                    session.send(marker)
                    session.wait(lambda: rows(db, "SELECT id FROM messages WHERE content=?", ("Echo: " + marker,)), marker)
                    session.send("/quit")
                    session.stop()
                    session.assert_restored()
                finally:
                    session.close()
                assert not rows(db, "SELECT id FROM agents WHERE state='waiting_approval'")
                assert rows(db, "SELECT agent_id,scope,epoch FROM workspace_grants ORDER BY agent_id") == grants
                assert rows(db, "SELECT agent_id,kind,scope,epoch FROM effect_grants ORDER BY agent_id,kind") == effect_grants
            # Process selection remains proposal-only even with an eligibility grant.
            # Use an explicitly selected real ELF and deliberately non-secret HOME/cache.
            process_home = workspace / "process-home"
            process_home.mkdir()
            policy_path = Path(directory) / "owner-process-policy.json"
            policy = {
                "version": 1, "executables": ["/usr/bin/true"], "path": ["/usr/bin"],
                "home": str(process_home), "cargo_home": str(process_home),
                "tmpdir": str(process_home), "authority": "same-user-unconfined",
                "network": "ambient-unrestricted", "output": "provider-context",
            }
            policy_path.write_text(json.dumps(policy))
            subprocess.run(
                [str(BINARY), "--db", str(db), "grant-process-workspace", root, scope, "--confirm"],
                check=True, capture_output=True, timeout=8,
            )
            effect_grants = rows(db, "SELECT agent_id,kind,scope,epoch FROM effect_grants ORDER BY agent_id,kind")
            for options, marker in [
                (("--process-workspace", scope, "--process-policy", str(policy_path)), "explicit process-only remains scripted"),
                (("--read-workspace", scope, "--write-workspace", scope, "--process-workspace", scope, "--process-policy", str(policy_path)), "explicit read-write-process remains scripted"),
            ]:
                session = Session(db, *options)
                try:
                    session.ready()
                    session.send(marker)
                    session.wait(lambda: rows(db, "SELECT id FROM messages WHERE content=?", ("Echo: " + marker,)), marker)
                    session.send("/quit")
                    session.stop()
                    session.assert_restored()
                finally:
                    session.close()
                assert not rows(db, "SELECT id FROM agents WHERE state='waiting_approval'")
                assert rows(db, "SELECT agent_id,scope,epoch FROM workspace_grants ORDER BY agent_id") == grants
                assert rows(db, "SELECT agent_id,kind,scope,epoch FROM effect_grants ORDER BY agent_id,kind") == effect_grants
            other_scope = json.loads(subprocess.run(
                [str(BINARY), "--db", str(db), "register-workspace", str(workspace), "--confirm"],
                check=True, capture_output=True, text=True, timeout=8,
            ).stdout)["scope"]
            assert scope != other_scope  # same physical root is NOT the same opaque ID
            bad_policy = Path(directory) / "unsupported-private-policy.json"
            bad_policy.write_text(json.dumps({**policy, "network": "no-network"}))
            process_rejections = [
                ("--process-workspace", scope),
                ("--process-policy", str(policy_path)),
                ("--process-workspace", "missing-scope", "--process-policy", str(policy_path)),
                ("--process-workspace", scope, "--process-policy", str(bad_policy)),
                ("--process-workspace", scope, "--process-policy", "relative-private-policy"),
                ("--read-workspace", other_scope, "--process-workspace", scope, "--process-policy", str(policy_path)),
                ("--write-workspace", other_scope, "--process-workspace", scope, "--process-policy", str(policy_path)),
                ("--read-workspace", scope, "--write-workspace", scope, "--process-workspace", other_scope, "--process-policy", str(policy_path)),
                ("--process-workspace", scope, "--process-policy", str(policy_path)),  # root replaced below
            ]
            workspace.rename(Path(directory) / "moved-workspace")
            workspace.mkdir()
            rejected_scope = scope
        else:
            # macOS has no confined backend yet; do not imply registered parity.
            rejected_scope = "missing-scope"
            process_rejections = [
                ("--process-workspace", "missing-scope", "--process-policy", "/missing-policy.json"),
                ("--process-workspace", "missing-scope"),
                ("--process-policy", "/missing-policy.json"),
            ]

        for options in process_rejections + [
            ("--read-workspace", rejected_scope),
            ("--write-workspace", rejected_scope),
            ("--read-workspace", rejected_scope, "--write-workspace", rejected_scope),
            ("--read-workspace", "different-scope", "--write-workspace", rejected_scope),
        ]:
            session = Session(db, *options)
            try:
                session.stop()
                assert session.process.returncode != 0, "invalid scope must reject startup"
                assert termios.tcgetattr(session.slave) == session.original, "rejection changed terminal settings"
                assert b"\x1b[?1049h" not in session.output, "rejection entered alternate screen"
                assert b"Transcript" not in session.output, "rejection drew a frontend frame"
            finally:
                session.close()
    print("PASS: PTY navigation, delegation, input, steering, cancellation, crash/retry, restoration and explicit Read/Write/Process proposal startup/rejection")


if __name__ == "__main__":
    main()
