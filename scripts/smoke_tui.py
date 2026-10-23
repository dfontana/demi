#!/usr/bin/env python3
"""Unix PTY smoke test for paused native TUI startup, input, and crash behavior.

Run after `cargo build --locked`: python3 scripts/smoke_tui.py
Uses disposable SQLite/workspace fixtures and Python's standard library only.
"""
import contextlib
import fcntl
import json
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
import uuid

BINARY = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/demi").resolve()
COMMANDS_WITH_PICKER_INSERT = {
    "/cancel", "/compact", "/direct", "/help", "/limits", "/quit", "/recover", "/resources", "/resume", "/retry", "/root", "/tree"
}


class Session:
    def __init__(self, db, *options, cwd):
        self.master, self.slave = pty.openpty()
        self.original = termios.tcgetattr(self.slave)
        self.width = 120
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, self.width, 0, 0))
        self.output = bytearray()
        self.db = db
        fake_home = cwd / ".fake-home"
        fake_config = cwd / ".fake-xdg-config"
        fake_home.mkdir(exist_ok=True)
        fake_config.mkdir(exist_ok=True)
        self.process = subprocess.Popen(
            [str(BINARY), "--db", str(db), *options],
            stdin=self.slave, stdout=self.slave, stderr=self.slave,
            cwd=cwd,
            env={
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "LANG": "C.UTF-8",
                "TERM": "xterm-256color",
                "HOME": str(fake_home),
                "XDG_CONFIG_HOME": str(fake_config),
            },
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
        try:
            state = rows(self.db, "SELECT name,state FROM agents ORDER BY rowid")
            events = rows(self.db, "SELECT kind FROM events ORDER BY id DESC LIMIT 8")
        except sqlite3.Error:
            state, events = [], []
        raise AssertionError(f"timeout: {label}; agents={state}; events={events}; terminal: {self.plain_output()[-6000:]!r}")

    def plain_output(self):
        return re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", self.output)

    def ready(self, target=b"Demi"):
        self.wait(
            lambda: b"Transcript" in self.output
            and b"PAUSED" in self.output
            and b"EMISSARY" in self.output
            and b"target:" + target in self.plain_output(),
            "paused emissary frame and visible input target",
        )

    def send(self, text):
        os.write(self.master, text.encode() + b"\r")
        if text in COMMANDS_WITH_PICKER_INSERT:
            # First Enter inserts the selected suggestion; the next submits it.
            os.write(self.master, b"\r")

    def key(self, data):
        os.write(self.master, data)

    def redraw(self):
        # A real resize forces a complete frame; concatenated incremental terminal
        # writes are not a reliable way to reconstruct unchanged screen cells.
        time.sleep(0.1)
        self.width = 121 if self.width == 120 else 120
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, self.width, 0, 0))
        self.process.send_signal(signal.SIGWINCH)

    def wait_frame(self, predicate, label):
        # A DB transition can precede the frontend's next 200-ms refresh. One
        # resize may therefore paint the old state, followed by cursor deltas
        # that omit unchanged characters. Retry real redraws and inspect only
        # output after a fresh clear, never accepting an earlier matching frame.
        self.drain()
        offset = len(self.output)
        self.redraw()
        next_redraw = time.monotonic() + 0.25

        def observed():
            nonlocal offset, next_redraw
            frame = self.output[offset:]
            clear = frame.rfind(b"\x1b[2J")
            if clear >= 0:
                text = re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", frame[clear:])
                if predicate(text):
                    return True
            if time.monotonic() >= next_redraw:
                offset = len(self.output)
                self.redraw()
                next_redraw = time.monotonic() + 0.25
            return False

        return self.wait(observed, label)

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


def codex_paused_start_smoke(cwd):
    """No-cache subscription launch/reopen reaches raw-mode UI without OAuth/network work."""
    config = cwd / "codex-models.json"
    config.write_text(json.dumps({
        "version": 1,
        "models": [{"model": "openai-codex/configured-pro"}, {"model": "openai-codex/configured-lite"}],
        "default": "configured-pro", "cheap": "configured-lite",
    }))
    db = cwd / "codex-paused.sqlite"
    for _ in range(2):
        session = Session(db, "--provider", "codex", "--model-config", str(config), cwd=cwd)
        try:
            session.ready()
            time.sleep(0.25)
            assert scalar(db, "SELECT count(*) FROM invocations") == 0
            assert not (cwd / ".fake-home/.local/state/demi/auth/chatgpt.json").exists()
            session.key(b"/log")
            session.wait(lambda: b"/login" in session.plain_output(), "subscription login discovery")
            session.key(b"\x1b")  # dismiss picker, not agent cancellation
            session.key(b"\x7f" * 4)
            session.send("/quit")
            session.stop()
            session.assert_restored()
        finally:
            session.close()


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


def seed_owned_tasks(db):
    """Private fixture only; initialize the current schema through the actual TUI.

    No public admin/headless command exists. Core tests cover task creation; this
    PTY fixture supplies completed history and dormant peers for navigation/input.
    """
    if not db.exists():
        session = Session(db, cwd=db.parent)
        try:
            session.ready()
            session.send("/quit")
            session.stop()
            session.assert_restored()
        finally:
            session.close()
    with contextlib.closing(sqlite3.connect(db)) as connection:
        unused = connection.execute("SELECT id FROM agents WHERE id=root_id AND NOT EXISTS(SELECT 1 FROM messages WHERE agent_id=agents.id)").fetchone()
        root = unused[0] if unused else str(uuid.uuid4())
        if not unused:
            branch = str(uuid.uuid4())
            connection.execute("INSERT INTO agents(id,root_id,name,state,depth) VALUES(?,?,'fixture-other','idle',0)", (root, root))
            connection.execute("INSERT INTO conversation_branches(id,root_id,foreground_id) VALUES(?,?,?)", (branch, root, root))
            connection.execute("INSERT INTO agent_branches VALUES(?,?)", (root, branch))
            connection.execute("INSERT INTO conversation_sessions(root_id,branch_id,paused) VALUES(?,?,1)", (root, branch))
            connection.execute("INSERT INTO agent_grants(agent_id) VALUES(?)", (root,))
        connection.execute("UPDATE agents SET task_epoch=1,task_attempt=1 WHERE id=?", (root,))
        connection.execute("INSERT OR IGNORE INTO task_executions VALUES(?,1,?)", (root, json.dumps({"cwd": str(db.parent)})))
        for role, content in [("user", "fixture source question"), ("assistant", "fixture root answer")]:
            connection.execute("INSERT INTO messages(agent_id,role,content) VALUES(?,?,?)", (root, role, content))
        child, run = str(uuid.uuid4()), str(uuid.uuid4())
        connection.execute("INSERT INTO agents(id,parent_id,root_id,name,state,depth,task_epoch,task_attempt) VALUES(?,?,?,'fixture-worker','idle',1,1,1)", (child, root, root))
        connection.execute("INSERT INTO agent_grants(agent_id) VALUES(?)", (child,))
        connection.execute("INSERT INTO task_executions VALUES(?,1,?)", (child, json.dumps({"cwd": str(db.parent)})))
        connection.execute("INSERT INTO messages(agent_id,role,content) VALUES(?,'user','fixture worker goal')", (child,))
        connection.execute("INSERT INTO runs(id,agent_id,generation,state,task_epoch,task_attempt) VALUES(?,?,0,'completed',1,1)", (run, child))
        connection.execute("UPDATE agents SET active_run=? WHERE id=?", (run, child))
        connection.execute("INSERT INTO messages(agent_id,role,content) VALUES(?,'assistant','fixture worker result')", (child,))
        connection.execute("UPDATE agents SET active_run=NULL WHERE id=?", (child,))
        connection.execute("INSERT INTO task_results VALUES(?,1,1,?,0,'completed','fixture worker result')", (child, run))
        intent = {"id": "provider:" + run, "run_id": run, "agent_id": child, "generation": 0, "class": "provider_billable", "version": "fixture", "target": "scripted", "scope": root, "policy": "fixture-no-replay", "operation_fingerprint": run, "recipient_key": None, "retry_of": None}
        connection.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES(?,?,?,0,?,'succeeded')", (intent["id"], run, child, json.dumps(intent)))
        connection.commit()
    return root, child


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


def double_escape(session):
    # Separate events rather than an ambiguous terminal escape-sequence prefix.
    session.key(b"\x1b")
    time.sleep(0.08)
    session.key(b"\x1b")
    time.sleep(0.08)


def conversation_tree_smoke(base):
    cwd = base / "conversation-tree"
    cwd.mkdir()
    marker = cwd / "workspace-marker"
    marker.write_text("workspace unchanged", encoding="utf-8")
    db = cwd / "tree.sqlite"
    session = Session(db, cwd=cwd)
    try:
        session.ready()
        root = session.wait(lambda: scalar(db, "SELECT id FROM agents WHERE id=root_id"), "tree root")
        for text in ["original first", "original second"]:
            session.send(text)
            session.wait(lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content=?", (root, "Echo: " + text)), "tree source reply")
        original = rows(db, "SELECT id,role,content FROM messages WHERE agent_id=? ORDER BY id", (root,))
        effects = scalar(db, "SELECT count(*) FROM invocations")
        double_escape(session)
        session.redraw()
        session.wait(lambda: b"Conversationtree" in re.sub(rb"\s+", b"", session.plain_output()), "double Escape opens tree")
        session.key(b"\x1b[6~")  # select the second USER message
        session.key(b"f")
        fork = session.wait(lambda: scalar(db, "SELECT foreground_id FROM conversation_branches WHERE parent_branch_id IS NOT NULL"), "fork creates inert path")
        assert scalar(db, "SELECT count(*) FROM messages WHERE agent_id=?", (fork,)) == 0
        assert scalar(db, "SELECT count(*) FROM branch_messages WHERE branch_id=(SELECT branch_id FROM agent_branches WHERE agent_id=?)", (fork,)) == 2
        assert scalar(db, "SELECT count(*) FROM invocations") == effects
        session.key(b"\x15edited fork message")  # edit remains UNSENT
        double_escape(session)
        session.redraw()
        session.wait(lambda: b"Conversationtree" in re.sub(rb"\s+", b"", session.plain_output()), "reopen tree before activation")
        session.key(b"a")
        session.redraw()
        session.wait(lambda: b"ACTIVATE:" in session.plain_output(), "explicit Wait Stop Cancel dialog")
        session.key(b"w")
        session.wait(lambda: scalar(db, "SELECT b.foreground_id FROM conversation_sessions s JOIN conversation_branches b ON b.id=s.branch_id") == fork, "Wait activates selected conversation")
        assert scalar(db, "SELECT paused FROM conversation_sessions") == 1
        assert scalar(db, "SELECT count(*) FROM invocations") == effects
        # The input target was already saved by the inert fork, so it cannot
        # prove the frontend has observed activation. Wait for the actual fresh
        # PAUSED branch header, not a DB write that predates the new token.
        branch = scalar(db, "SELECT branch_id FROM agent_branches WHERE agent_id=?", (fork,))
        paused_header = ("PAUSED·branch" + branch[:8] + "·Inputtarget:").encode()
        session.wait_frame(lambda frame: paused_header in re.sub(rb"\s+", b"", frame), "UI observes new paused activation token before send")
        session.key(b"\r")  # explicit send, not navigation
        session.wait(lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: edited fork message'", (fork,)), "edited fork reply after explicit send")
        effects = scalar(db, "SELECT count(*) FROM invocations")
        double_escape(session)
        session.key(b"\x1b[A\r")  # lateral browsing of original path
        session.redraw()
        session.wait(lambda: b"HISTORYREAD-ONLY" in re.sub(rb"\s+", b"", session.plain_output()), "history cannot silently become input target")
        time.sleep(0.3)
        assert scalar(db, "SELECT count(*) FROM invocations") == effects
        assert rows(db, "SELECT id,role,content FROM messages WHERE agent_id=? ORDER BY id", (root,)) == original
        assert marker.read_text(encoding="utf-8") == "workspace unchanged"
        session.send("/root")
        session.send("/tree")  # discoverable action uses the same actual navigator
        time.sleep(0.1)
        session.key(b"\x1b")
        time.sleep(0.08)
        session.send("/quit")
        session.stop()
        session.assert_restored()
    finally:
        session.close()
    session = Session(db, cwd=cwd)
    try:
        name = scalar(db, "SELECT name FROM agents WHERE id=?", (fork,)).encode()
        session.ready(target=name)
        time.sleep(0.3)
        assert scalar(db, "SELECT count(*) FROM invocations") == effects
        assert scalar(db, "SELECT count(*) FROM agents WHERE id=root_id") == 1
        session.send("/quit")
        session.stop()
        session.assert_restored()
    finally:
        session.close()


def worker_tree_and_import_smoke(base):
    cwd = base / "worker-tree-import"
    cwd.mkdir()
    marker = cwd / "workspace-marker"
    marker.write_text("workspace unchanged", encoding="utf-8")
    db = cwd / "tree.sqlite"
    root, worker = seed_owned_tasks(db)
    with contextlib.closing(sqlite3.connect(db)) as connection:
        connection.execute("UPDATE agents SET name='Demi' WHERE id=?", (root,))
        connection.commit()

    root_branch = scalar(db, "SELECT branch_id FROM agent_branches WHERE agent_id=?", (root,))
    worker_messages = rows(db, "SELECT id,role,content FROM messages WHERE agent_id=? ORDER BY id", (worker,))
    root_messages = rows(db, "SELECT id,role,content FROM messages WHERE agent_id=? ORDER BY id", (root,))
    root_users = [message for message in root_messages if message[1] == "user"]
    worker_user = next(message for message in worker_messages if message[1] == "user")
    assert rows(
        db,
        "SELECT message_id FROM branch_messages WHERE branch_id=? AND message_id=?",
        (root_branch, worker_user[0]),
    ) == [], "worker transcript is not part of the foreground branch"
    assert rows(
        db,
        "SELECT message_id FROM branch_messages WHERE branch_id=? AND message_id=?",
        (root_branch, root_users[0][0]),
    ) == [(root_users[0][0],)]
    source_result = rows(
        db,
        "SELECT status,text,run_id,generation FROM task_results WHERE agent_id=? AND task_epoch=1 AND task_attempt=1",
        (worker,),
    )
    assert len(source_result) == 1
    source_state = scalar(db, "SELECT state FROM agents WHERE id=?", (worker,))
    session = Session(db, cwd=cwd)
    try:
        session.ready()
        session.key(b"\t")
        session.redraw()
        worker_name = scalar(db, "SELECT name FROM agents WHERE id=?", (worker,)).encode()
        session.wait(lambda: b"target:" + worker_name in session.plain_output(), "select completed worker input target")

        # Discoverable /tree from a worker must show the foreground branch boundary,
        # not the worker's unrelated user message.
        session.send("/tree")
        session.redraw()
        session.wait(lambda: b"Conversationtree" in re.sub(rb"\s+", b"", session.plain_output()), "tree from worker opens")
        session.key(b"f")
        fork = session.wait(
            lambda: scalar(db, "SELECT foreground_id FROM conversation_branches WHERE parent_branch_id IS NOT NULL ORDER BY rowid DESC LIMIT 1"),
            "fork selected foreground user boundary from worker view",
        )
        assert scalar(db, "SELECT fork_message_id FROM conversation_branches WHERE foreground_id=?", (fork,)) == root_users[0][0]
        assert scalar(db, "SELECT count(*) FROM branch_messages WHERE branch_id=(SELECT id FROM conversation_branches WHERE foreground_id=?)", (fork,)) == 0
        assert scalar(db, "SELECT count(*) FROM messages WHERE agent_id=?", (fork,)) == 0
        assert scalar(db, "SELECT count(*) FROM invocations") == 1
        assert rows(db, "SELECT id,role,content FROM messages WHERE agent_id=? ORDER BY id", (root,)) == root_messages
        assert rows(db, "SELECT id,role,content FROM messages WHERE agent_id=? ORDER BY id", (worker,)) == worker_messages
        assert scalar(db, "SELECT state FROM agents WHERE id=?", (worker,)) == source_state
        assert rows(db, "SELECT status,text,run_id,generation FROM task_results WHERE agent_id=? AND task_epoch=1 AND task_attempt=1", (worker,)) == source_result
        assert scalar(db, "SELECT branch_id FROM conversation_sessions WHERE root_id=?", (root,)) == root_branch
        assert marker.read_text(encoding="utf-8") == "workspace unchanged"

        # Exercise the other entry point from the same worker. Double Escape must
        # likewise resolve the branch foreground before the tree is actionable.
        session.key(b"\x15")
        session.send("/root")
        session.key(b"\t")
        session.redraw()
        session.wait(lambda: b"target:" + worker_name in session.plain_output(), "return to completed worker before gesture")
        double_escape(session)
        session.redraw()
        session.wait(lambda: b"Conversationtree" in re.sub(rb"\s+", b"", session.plain_output()), "double Escape from worker opens tree")
        session.key(b"\r")
        paused_header = ("PAUSED·branch" + root_branch[:8] + "·Inputtarget:Demi").encode()
        session.wait_frame(lambda frame: paused_header in re.sub(rb"\s+", b"", frame), "fresh active foreground frame before resume")
        session.send("/resume")
        session.wait_frame(lambda frame: b"resumed" in frame, "resume active foreground before history import")

        # Select the new branch and try importing a valid completed result from a
        # historical view. Rejection must preserve the editor and every durable row.
        session.send("/tree")
        session.key(b"\x1b[B")
        session.key(b"\r")
        session.redraw()
        session.wait(lambda: b"HISTORYREAD-ONLY" in re.sub(rb"\s+", b"", session.plain_output()), "browse fork as read-only history")
        messages_before = rows(db, "SELECT id,agent_id,role,content FROM messages ORDER BY id")
        invocations_before = rows(db, "SELECT id,agent_id,state,intent,outcome FROM invocations ORDER BY id")
        mail_before = rows(db, "SELECT id,target_id,source_id,kind,content,status,triggering FROM mail ORDER BY id")
        session_before = rows(db, "SELECT branch_id,epoch,paused,pending_branch,pending_mode FROM conversation_sessions WHERE root_id=?", (root,))
        activation_events_before = scalar(db, "SELECT count(*) FROM events WHERE kind='conversation_activated'")
        session.key(b"\x15")
        import_command = f"/import {worker} 1 1"
        session.send(import_command)
        session.redraw()
        guidance = b"active foreground"
        session.wait(lambda: guidance in session.plain_output(), "historical import rejected with destination guidance")
        assert rows(db, "SELECT id,agent_id,role,content FROM messages ORDER BY id") == messages_before
        assert rows(db, "SELECT id,agent_id,state,intent,outcome FROM invocations ORDER BY id") == invocations_before
        assert rows(db, "SELECT id,target_id,source_id,kind,content,status,triggering FROM mail ORDER BY id") == mail_before
        assert rows(db, "SELECT branch_id,epoch,paused,pending_branch,pending_mode FROM conversation_sessions WHERE root_id=?", (root,)) == session_before
        assert scalar(db, "SELECT count(*) FROM events WHERE kind='conversation_activated'") == activation_events_before
        assert marker.read_text(encoding="utf-8") == "workspace unchanged"

        # The same exact source import remains available from the active foreground.
        session.key(b"\x15")
        session.send("/root")
        session.send("/resume")
        before_active_import = scalar(db, "SELECT count(*) FROM invocations")
        active_session_before = rows(db, "SELECT branch_id,epoch,paused FROM conversation_sessions WHERE root_id=?", (root,))
        session.send(import_command)
        session.wait(
            lambda: scalar(db, "SELECT count(*) FROM invocations") == before_active_import + 1
            and scalar(db, "SELECT state FROM agents WHERE id=?", (root,)) == "idle",
            "active foreground import produces exactly one completed provider turn",
        )
        imported = rows(
            db,
            "SELECT content FROM messages WHERE agent_id=? AND role='user' AND content LIKE '%imported_worker_findings%' ORDER BY id DESC LIMIT 1",
            (root,),
        )
        assert len(imported) == 1
        provenance = json.loads(imported[0][0])["imported_worker_findings"]
        assert provenance["worker_id"] == worker
        assert provenance["task_epoch"] == 1 and provenance["task_attempt"] == 1
        assert provenance["result"]["run_id"] == source_result[0][2]
        assert provenance["result"]["text"] == source_result[0][1]
        assert [message["message_id"] for message in provenance["messages"]] == [row[0] for row in worker_messages]
        assert rows(db, "SELECT branch_id,epoch,paused FROM conversation_sessions WHERE root_id=?", (root,)) == active_session_before
        time.sleep(0.3)
        session.drain()
        assert scalar(db, "SELECT count(*) FROM invocations") == before_active_import + 1
        assert scalar(db, "SELECT state FROM agents WHERE id=?", (worker,)) == source_state
        assert rows(db, "SELECT status,text,run_id,generation FROM task_results WHERE agent_id=? AND task_epoch=1 AND task_attempt=1", (worker,)) == source_result
        assert marker.read_text(encoding="utf-8") == "workspace unchanged"
        session.send("/quit")
        session.stop()
        session.assert_restored()
    finally:
        session.close()

    session = Session(db, cwd=cwd)
    try:
        session.ready()
        time.sleep(0.3)
        assert scalar(db, "SELECT count(*) FROM invocations") == 2, "completed imported turn replayed after reopen"
        session.send("/quit")
        session.stop()
        session.assert_restored()
    finally:
        session.close()


def compaction_smoke(base):
    cwd = base / "compaction"
    cwd.mkdir()
    db = cwd / "state.sqlite"
    session = Session(db, cwd=cwd)
    try:
        session.ready()
        root = scalar(db, "SELECT id FROM agents WHERE id=root_id")
        for n in range(6):
            text = f"compaction fixture goal {n}"
            session.send(text)
            session.wait(lambda: rows(db, "SELECT id FROM messages WHERE agent_id=? AND content=?", (root, "Echo: " + text)), "fixture reply")
        original = rows(db, "SELECT id,agent_id,role,content FROM messages ORDER BY id")
        session.send("/compact preserve goals and remaining tests")
        session.wait(lambda: scalar(db, "SELECT count(*) FROM context_summaries") == 1 and scalar(db, "SELECT state FROM agents WHERE id=?", (root,)) == "idle", "focused compaction maintenance")
        assert rows(db, "SELECT id,agent_id,role,content FROM messages ORDER BY id") == original
        record = json.loads(scalar(db, "SELECT record FROM context_summaries"))
        assert record["metadata"]["model"] == {"provider": "scripted", "model": "deterministic"}
        assert record["metadata"]["usage"]["total_tokens"] is None
        assert "SCRIPTED FIXTURE" in record["text"]
        count = scalar(db, "SELECT count(*) FROM invocations")
        session.send("/quit")
        session.stop()
        session.assert_restored()
    finally:
        session.close()
    session = Session(db, cwd=cwd)
    try:
        session.ready()
        time.sleep(0.35)
        assert scalar(db, "SELECT count(*) FROM invocations") == count
        session.send("/quit")
        session.stop()
        session.assert_restored()
    finally:
        session.close()


def main():
    with tempfile.TemporaryDirectory(prefix="demi-tui-") as directory:
        cwd = Path(directory)
        db = cwd / "state.sqlite"
        root, child = seed_owned_tasks(db)
        other_root, _other_child = seed_owned_tasks(db)
        with contextlib.closing(sqlite3.connect(db)) as connection:
            # Reuse only deterministic records from the public scripted fixture. The
            # test-only state adjustments make a selected Ready task and another root
            # observable; no production fault command or real workspace is involved.
            connection.execute("UPDATE agents SET name='Demi',state='idle',active_run=NULL WHERE id=?", (root,))
            connection.execute("UPDATE agents SET state='ready',active_run=NULL WHERE id=?", (child,))
            connection.execute("UPDATE agents SET state='ready',active_run=NULL WHERE id=?", (other_root,))
            connection.commit()

        # Isolated conventional resources prove discovery uses this project/fake HOME only.
        skill_dir = cwd / ".agents" / "skills" / "pty-skill"
        skill_dir.mkdir(parents=True)
        (skill_dir / "SKILL.md").write_text(
            "---\nname: pty-skill\ndescription: disposable PTY skill\n---\nUse this fixture only.\n",
            encoding="utf-8",
        )
        prompt_dir = cwd / ".pi" / "prompts"
        prompt_dir.mkdir(parents=True)
        greeting_lines = [
            "HIDDEN_FIRST_LINE_OF_TEMPLATE",
            *[f"template line {index:02}: wrapped words repeat " * 2 for index in range(1, 35)],
            "VISIBLE_LAST_LINE_OF_TEMPLATE Hello {{who}}!",
        ]
        (prompt_dir / "greeting.md").write_text(
            "---\nname: greeting\ndescription: disposable prompt\n---\n"
            + "\n".join(greeting_lines)
            + "\n",
            encoding="utf-8",
        )
        home_skill_dir = cwd / ".fake-home" / ".agents" / "skills" / "user-skill"
        home_skill_dir.mkdir(parents=True)
        (home_skill_dir / "SKILL.md").write_text(
            "---\nname: user-skill\ndescription: disposable user skill\n---\nUser skill fixture.\n",
            encoding="utf-8",
        )
        user_prompt_dir = cwd / ".fake-xdg-config" / "demi" / "prompts"
        user_prompt_dir.mkdir(parents=True)
        (user_prompt_dir / "user-greeting.md").write_text(
            "---\nname: user-greeting\ndescription: disposable XDG prompt\n---\nHi {{who}}!\n",
            encoding="utf-8",
        )

        # Opening is paused even with Ready work in the selected tree and another root.
        session = Session(db, "--max-workers", "2", "--max-fanout", "3", cwd=cwd)
        try:
            session.ready()
            message_count = scalar(db, "SELECT count(*) FROM messages")
            claims_before_resource_preview = claimed_count(db, root)
            session.send("/prompt greeting who=Tester")
            session.redraw()
            if sys.platform == "linux":
                session.wait(
                    lambda: b"HIDDEN_FIRST_LINE_OF_TEMPLATE" in session.plain_output(),
                    "multiline prompt auto-opens a review preview with its first line visible",
                )
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                assert claimed_count(db, root) == claims_before_resource_preview
                for _ in range(8):
                    session.key(b"\x1b[6~")
                    time.sleep(0.02)
                session.redraw()
                session.wait(
                    lambda: b"VISIBLE_LAST_LINE_OF_TEMPLATE" in session.plain_output(),
                    "PageDown reaches the final wrapped prompt line before any provider schedule",
                )
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                assert claimed_count(db, root) == claims_before_resource_preview
                preview_top_start = len(session.output)
                for _ in range(8):
                    session.key(b"\x1b[5~")
                    time.sleep(0.02)
                session.key(b"\x1b[B")
                time.sleep(0.02)
                session.key(b"\x1b[A")
                time.sleep(0.02)
                session.redraw()
                session.wait(
                    lambda: b"HIDDEN_FIRST_LINE_OF_TEMPLATE" in session.output[preview_top_start:],
                    "PageUp and arrows return to the first prompt lines",
                )
                session.key(b"\r")
                session.wait(
                    lambda: b"Preview confirmed" in session.plain_output(),
                    "Enter confirms preview and returns to the unsent editor",
                )
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                assert claimed_count(db, root) == claims_before_resource_preview
                preview_reopen_start = len(session.output)
                session.key(b"\x0f")
                session.redraw()
                session.wait(
                    lambda: b"HIDDEN_FIRST_LINE_OF_TEMPLATE" in session.output[preview_reopen_start:],
                    "Ctrl+O reopens preview of the current expanded input",
                )
                session.key(b"\x1b")
                time.sleep(0.08)
                session.redraw()
                session.wait(
                    lambda: b"Preview dismissed" in session.plain_output(),
                    "Escape dismisses preview without submitting",
                )
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                assert claimed_count(db, root) == claims_before_resource_preview
                session.key(b"\x15")
                session.send("/prompt user-greeting who=Tester")
                session.redraw()
                session.wait(lambda: b"Hi" in session.plain_output(), "XDG user prompt discovery")
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                session.key(b"\r")
                session.key(b"\x15")
            elif sys.platform == "darwin":
                session.wait(
                    lambda: b"text resource discovery is unavailable; no prompts were loaded" in session.plain_output(),
                    "macOS prompt selection fails closed without blocking ordinary TUI startup",
                )
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                assert claimed_count(db, root) == claims_before_resource_preview
                session.key(b"\x15")
                session.send("/resources")
                session.redraw()
                session.wait(
                    lambda: b"resource filesystem backend failed closed" in session.plain_output()
                    and b"no skills or prompts were loaded" in session.plain_output(),
                    "macOS resource status does not claim discovery succeeded",
                )
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                assert claimed_count(db, root) == claims_before_resource_preview
                session.send("/skill pty-skill")
                session.redraw()
                session.wait(
                    lambda: b"text resource discovery is unavailable; no skills were loaded" in session.plain_output(),
                    "macOS skill selection fails closed without disabling ordinary native tools",
                )
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                assert claimed_count(db, root) == claims_before_resource_preview
                session.key(b"\x15")
            if sys.platform == "linux":
                session.key(b"/pty")
                session.wait(lambda: b"/pty-skill" in session.plain_output(), "discovered skill in picker")
                session.key(b"\r")
                session.wait(lambda: b"pty-skill" in session.plain_output(), "picker inserted explicit skill command")
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                session.key(b"\r")
                session.redraw()
                session.wait(
                    lambda: b"project-agent-skills" in session.plain_output(),
                    "skill selection loaded editor page without sending",
                )
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                session.key(b"\r")
                session.key(b"\x15")
                session.send("/skill user-skill")
                session.redraw()
                session.wait(lambda: b"user-agent-skills" in session.plain_output(), "HOME user skill discovery")
                assert scalar(db, "SELECT count(*) FROM messages") == message_count
                session.key(b"\r")
                session.key(b"\x15")
            elif sys.platform == "darwin":
                session.key(b"\x15")
            session.send("/limits")
            session.redraw()
            session.wait(
                lambda: b"2" in session.plain_output()
                and b"3;" in session.plain_output()
                and b"32" in session.plain_output(),
                "limits command submitted",
            )
            session.redraw()
            session.wait(
                lambda: b"2" in session.plain_output()
                and b"3;" in session.plain_output()
                and b"32" in session.plain_output(),
                "configured real session limits",
            )
            assert_quiet_while_paused(session, db, root, child, other_root, "initial open")
            session.send("/direct")
            session.wait(lambda: b"DIRECT" in session.plain_output(), "direct-mode toggle")
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (child,)) == "ready"
            session.send("/direct")
            session.redraw()
            session.wait(lambda: b"Emissary mode restored" in session.plain_output(), "emissary-mode restore")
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
            # The viewed target persists, but direct mode does not survive reopen.
            session.send("/direct")
            session.redraw()
            session.wait(lambda: b"Direct work enabled" in session.plain_output(), "direct mode before close")
            session.wait(lambda: scalar(db, "SELECT agent_id FROM task_input_targets WHERE root_id=?", (root,)) == child, "durable viewed input target")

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
            child_name = scalar(db, "SELECT name FROM agents WHERE id=?", (child,)).encode()
            session.ready(target=child_name)
            session.send("/limits")
            session.redraw()
            session.wait(
                lambda: b"4;" in session.plain_output() and b"32" in session.plain_output(),
                "reopened limits command submitted",
            )
            session.redraw()
            session.wait(
                lambda: b"4;" in session.plain_output() and b"32" in session.plain_output(),
                "configured defaults reset on reopen",
            )
            session.send("/root")
            session.wait(lambda: scalar(db, "SELECT agent_id FROM task_input_targets WHERE root_id=?", (root,)) == root, "return to emissary input target")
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

        # Same-version reopen presents known/unknown evidence and explicit choices
        # without provider, tool or maintenance work. Dismissal and /resume do not
        # implicitly replay an ambiguous operation.
        session = Session(db, cwd=cwd)
        try:
            session.wait(lambda: b"Pausedrecovery" in re.sub(rb"\s+", b"", session.plain_output()), "guided paused recovery panel")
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
            session.key(b"\x1b")
            session.redraw()
            session.send("/resume")
            time.sleep(0.4)
            session.drain()
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (root,)) == "needs_attention"
            assert scalar(db, "SELECT state FROM agents WHERE id=?", (other_root,)) == "ready"
            assert scalar(db, "SELECT count(*) FROM invocations WHERE agent_id=?", (root,)) == invocation_count
            assert claimed_count(db, root) == claim_count
            assert not rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: crash recovery marker'", (root,))
            old_effects = rows(db, "SELECT id,state,intent,evidence FROM invocations WHERE agent_id=? ORDER BY seq", (root,))
            session.output.clear()
            session.send("/recover")
            session.wait(lambda: b"Pausedrecovery" in re.sub(rb"\s+", b"", session.plain_output()), "explicit guided recovery pane")
            session.key(b"i")
            fresh = session.wait(lambda: scalar(db, "SELECT id FROM agents WHERE name='Recovery investigation' AND state='idle' ORDER BY rowid DESC LIMIT 1"), "explicit agent-led fresh recovery attempt")
            assert fresh != root
            assert rows(db, "SELECT id,state,intent,evidence FROM invocations WHERE agent_id=? ORDER BY seq", (root,)) == old_effects
            assert scalar(db, "SELECT count(*) FROM events WHERE kind='recovery_linked_attempt'") == 1
            assert not rows(db, "SELECT id FROM messages WHERE agent_id=? AND content='Echo: crash recovery marker'", (root,))
            session.send("/quit")
            session.stop()
            session.assert_restored()
        finally:
            session.close()

        session = Session(db, cwd=cwd)
        try:
            session.wait(lambda: b"Transcript" in session.output, "restored recovered-task transcript")
            time.sleep(0.35)
            session.stop(signal.SIGTERM)
            session.assert_restored()
        finally:
            session.close()

        conversation_tree_smoke(cwd)
        worker_tree_and_import_smoke(cwd)
        compaction_smoke(cwd)
        codex_paused_start_smoke(cwd)

    print(
        "PASS: conversation tree/fork unsent edit/explicit paused activation/lateral history/workspace unchanged; PTY input navigation/targeting, picker-safe /direct and /resume, paused startup, "
        "conversation-only scheduling, steering/cancel, focused compaction, guided crash recovery with fresh linked investigation, reopen without replay, no-cache Codex paused launch/reopen/login discovery, and terminal restoration"
    )


if __name__ == "__main__":
    main()
