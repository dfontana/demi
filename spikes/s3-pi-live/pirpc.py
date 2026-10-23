"""Minimal Pi RPC driver for spike S3 (stdlib only).

Spawns `pi --mode rpc ...`, splits stdout only on LF, timestamps every record
into a raw log (one JSON per line: {"t": secs, "dir": "in"|"out"|"err", "rec": ...}),
and offers send()/wait_for() helpers for scripted experiments.
"""
import json
import os
import subprocess
import threading
import time

PI = os.environ.get("PI_BIN", "pi")
MODEL = ["--model", "openai-codex/gpt-6-luna", "--thinking", "minimal"]


class Pi:
    def __init__(self, args, cwd, log_path, env=None):
        self.t0 = time.time()
        self.log = open(log_path, "a", buffering=1)
        self.records = []
        self.cond = threading.Condition()
        self.argv = [PI, "--mode", "rpc", *args]
        self._w("meta", {"argv": self.argv, "cwd": cwd})
        self.proc = subprocess.Popen(
            self.argv, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, env={**os.environ, **(env or {})},
        )
        self.exit_code = None
        threading.Thread(target=self._read_out, daemon=True).start()
        threading.Thread(target=self._read_err, daemon=True).start()
        self._n = 0

    def _w(self, d, rec):
        self.log.write(json.dumps({"t": round(time.time() - self.t0, 3), "dir": d, "rec": rec}) + "\n")

    def _read_out(self):
        buf = b""
        while True:
            chunk = self.proc.stdout.read1(65536)
            if not chunk:
                break
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                line = line.rstrip(b"\r")
                try:
                    rec = json.loads(line)
                except Exception:
                    rec = {"_unparsed": line.decode("utf-8", "replace")}
                self._w("out", rec)
                with self.cond:
                    self.records.append((time.time() - self.t0, rec))
                    self.cond.notify_all()
        self.exit_code = self.proc.wait()
        self._w("meta", {"exit": self.exit_code})
        with self.cond:
            self.cond.notify_all()

    def _read_err(self):
        for line in self.proc.stderr:
            self._w("err", line.decode("utf-8", "replace").rstrip("\n"))

    def send(self, rec, with_id=True):
        if with_id and "id" not in rec and rec.get("type") != "extension_ui_response":
            self._n += 1
            rec = {"id": f"r{self._n}", **rec}
        self._w("in", rec)
        self.proc.stdin.write((json.dumps(rec) + "\n").encode())
        self.proc.stdin.flush()
        return rec.get("id")

    def wait_for(self, pred, timeout=120, start=0):
        """Return (index, record) of first record at index>=start matching pred."""
        deadline = time.time() + timeout
        with self.cond:
            i = start
            while True:
                while i < len(self.records):
                    if pred(self.records[i][1]):
                        return i, self.records[i][1]
                    i += 1
                if self.exit_code is not None:
                    raise RuntimeError("pi exited")
                left = deadline - time.time()
                if left <= 0:
                    raise TimeoutError(str(pred))
                self.cond.wait(left)

    def call(self, rec, timeout=60):
        rid = self.send(rec)
        _, r = self.wait_for(lambda x: x.get("type") == "response" and x.get("id") == rid, timeout)
        return r

    def mark(self, note):
        self._w("note", note)

    def close(self, timeout=20):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            self.proc.wait(5)
        time.sleep(0.2)
        return self.proc.returncode


def types(pi, start=0):
    return [
        (round(t, 2), r.get("type"), r.get("command") or r.get("method") or
         (r.get("assistantMessageEvent") or {}).get("type") or "")
        for t, r in pi.records[start:]
    ]


def compact_types(pi, start=0):
    """Collapse runs of identical message_update deltas for readable output."""
    out = []
    for t, ty, sub in types(pi, start):
        key = (ty, sub)
        if out and out[-1][1:3] == key and ty == "message_update":
            out[-1] = (out[-1][0], ty, sub, out[-1][3] + 1)
        else:
            out.append((t, ty, sub, 1))
    return out
