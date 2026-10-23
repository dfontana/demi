#!/usr/bin/env python3
"""S4 driver: spawn `claude -p` stream-json, log every record, run scenarios.

Usage: python3 drive.py <scenario> [args]   (see SCENARIOS at bottom)
Raw logs: /tmp/demi-spikes/s4/<scenario>-<ts>.jsonl, one {"t","dir","rec"} per line.
Run only inside disposable repos under /tmp. Live model calls (haiku, effort low).
"""
import json, os, subprocess, sys, threading, time, uuid, queue

OUT = "/tmp/demi-spikes/s4"
BASE = ["claude", "-p", "--input-format", "stream-json", "--output-format", "stream-json",
        "--verbose", "--include-partial-messages", "--permission-prompt-tool", "stdio",
        "--model", "haiku", "--effort", "low"]


def mkrepo(name):
    d = f"/tmp/demi-s4-{name}"
    if not os.path.isdir(d):
        os.makedirs(d)
        subprocess.run(["git", "init", "-q", d], check=True)
        open(f"{d}/hello.txt", "w").write("hello world\n")
    return d


class Claude:
    def __init__(self, name, cwd, args=(), env=None, session=None, resume=None, replay=True):
        os.makedirs(OUT, exist_ok=True)
        self.sid = resume or session or str(uuid.uuid4())
        argv = list(BASE)
        argv += ["--resume", resume] if resume else ["--session-id", self.sid]
        if replay:
            argv.append("--replay-user-messages")
        argv += list(args)
        e = dict(os.environ)
        for k in [k for k in e if k.startswith("CLAUDE")]:  # strip parent Claude session markers
            del e[k]
        e["CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS"] = "1"
        e.update(env or {})
        self.log = open(f"{OUT}/{name}-{int(time.time())}-{os.getpid()}.jsonl", "w")
        self.t0 = time.time()
        self._w({"argv": argv, "cwd": cwd, "sid": self.sid}, "meta")
        self.p = subprocess.Popen(argv, cwd=cwd, env=e, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, bufsize=1)
        self.recs = []          # all stdout records
        self.cv = threading.Condition()
        self.auto = None        # fn(rec) -> response dict | None for can_use_tool
        threading.Thread(target=self._rd, daemon=True).start()
        threading.Thread(target=self._err, daemon=True).start()

    def _w(self, rec, d):
        line = json.dumps({"t": round(time.time() - self.t0, 3), "dir": d, "rec": rec}) + "\n"
        for _ in range(50):  # /tmp is a shared quota'd tmpfs; retry transient EDQUOT
            try:
                self.log.write(line); self.log.flush(); return
            except OSError:
                time.sleep(0.2)

    def _rd(self):
        for line in self.p.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                r = json.loads(line)
            except Exception:
                r = {"_unparsed": line}
            self._w(r, "out")
            with self.cv:
                self.recs.append(r)
                self.cv.notify_all()
            if self.auto and r.get("type") == "control_request" and r["request"].get("subtype") == "can_use_tool":
                resp = self.auto(r)
                if resp is not None:
                    self.respond(r["request_id"], resp)
        with self.cv:
            self.recs.append({"type": "_eof"})
            self.cv.notify_all()

    def _err(self):
        for line in self.p.stderr:
            self._w(line.rstrip("\n"), "stderr")

    def send(self, obj):
        self._w(obj, "in")
        self.p.stdin.write(json.dumps(obj) + "\n")
        self.p.stdin.flush()

    def user(self, text, priority=None, uid=None, **kw):
        m = {"type": "user", "uuid": uid or str(uuid.uuid4()), "session_id": "", "parent_tool_use_id": None,
             "message": {"role": "user", "content": text}, "origin": {"kind": "human"}}
        if priority:
            m["priority"] = priority
        m.update(kw)
        self.send(m)
        return m["uuid"]

    def control(self, subtype, **kw):
        rid = "req_" + uuid.uuid4().hex[:8]
        self.send({"type": "control_request", "request_id": rid, "request": {"subtype": subtype, **kw}})
        return rid

    def respond(self, rid, response):
        self.send({"type": "control_response",
                   "response": {"subtype": "success", "request_id": rid, "response": response}})

    def wait(self, pred, timeout=90, start=0):
        end = time.time() + timeout
        with self.cv:
            i = start
            while True:
                while i < len(self.recs):
                    r = self.recs[i]
                    i += 1
                    if pred(r):
                        return r
                    if r.get("type") == "_eof":
                        raise RuntimeError("eof")
                left = end - time.time()
                if left <= 0:
                    raise TimeoutError
                self.cv.wait(left)

    def wait_resp(self, rid, timeout=60):
        return self.wait(lambda r: r.get("type") == "control_response" and r["response"].get("request_id") == rid, timeout)

    def mark(self):
        with self.cv:
            return len(self.recs)

    def close(self):
        try:
            self.p.stdin.close()
        except Exception:
            pass
        try:
            self.p.wait(20)
        except subprocess.TimeoutExpired:
            self.p.terminate()
            self.p.wait(10)
        self._w({"exit": self.p.returncode}, "meta")
        time.sleep(0.2)
        self.log.close()


def is_t(t, sub=None):
    return lambda r: r.get("type") == t and (sub is None or r.get("subtype") == sub)


def is_cut(name=None):
    return lambda r: (r.get("type") == "control_request" and r["request"].get("subtype") == "can_use_tool"
                      and (name is None or r["request"].get("tool_name") == name))


def is_tooluse(name="Bash"):
    return lambda r: (r.get("type") == "assistant" and any(
        b.get("type") == "tool_use" and b.get("name") == name for b in r["message"]["content"]))


def init(c, **kw):
    rid = c.control("initialize", **kw)
    return c.wait_resp(rid)


# ---------------- scenarios ----------------

def s_init(d):
    """1+6: initialize, a trivial turn, get_context_usage idle, get_usage."""
    c = Claude("init", d, ["--permission-mode", "default"])
    init(c, hooks=None, supportedDialogKinds=["probe_unknown_kind"])
    c.wait_resp(c.control("get_context_usage", detail="summary"))
    c.wait_resp(c.control("get_usage"))
    c.wait_resp(c.control("mcp_status"))
    c.user("Reply with the single word: ok")
    c.wait(is_t("result"))
    c.wait_resp(c.control("get_context_usage", detail="summary"))
    c.wait_resp(c.control("get_usage"))
    c.wait_resp(c.control("get_session_cost"))
    time.sleep(2)
    c.close()
    print(c.sid)


SLEEPS = ("Run these three bash commands one at a time, each as a separate Bash tool call, sequentially: "
          "`sleep 2; echo A`, then `sleep 2; echo B`, then `sleep 2; echo C`. Then say done.")


LONG = "Run the bash command `sleep 8; echo LONG1` and then `sleep 8; echo LONG2`, as two separate sequential Bash calls."


def allow_all(r):
    return {"behavior": "allow", "updatedInput": r["request"]["input"]}


def s_steer(d):
    """2: next/later/now while a tool turn runs; cancel_async_message."""
    c = Claude("steer", d, ["--permission-mode", "default"])
    c.auto = allow_all
    init(c)
    c.user(SLEEPS)
    c.wait(is_tooluse())
    time.sleep(0.5)
    c.user("STEER-NEXT: after finishing, also say the word BANANA.", priority="next")
    c.user("STEER-LATER: now say the word CHERRY only.", priority="later")
    u = c.user("STEER-CANCELLED: say the word DURIAN.", priority="later")
    time.sleep(0.3)
    c.wait_resp(c.control("cancel_async_message", message_uuid=u))
    # wait for two results (turn 1 incl. next, turn 2 for later)
    m = 0
    for _ in range(2):
        r = c.wait(is_t("result"), 120, m)
        m = c.recs.index(r) + 1
    time.sleep(3)
    # now: priority now while a tool turn runs
    m = c.mark()
    c.user(SLEEPS)
    c.wait(is_tooluse(), 60, m)
    time.sleep(1.0)
    c.user("STEER-NOW: stop and just say the word ELDERBERRY.", priority="now")
    r = c.wait(is_t("result"), 120, m)
    m = c.recs.index(r) + 1
    try:
        c.wait(is_t("result"), 60, m)
    except TimeoutError:
        pass
    time.sleep(3)
    c.close()
    print(c.sid)


def s_interrupt(d):
    """3: interrupt with and without cancel_queued."""
    c = Claude("interrupt", d, ["--permission-mode", "default"])
    c.auto = allow_all
    init(c)
    for cq in (False, True):
        m = c.mark()
        c.user(LONG)
        c.wait(is_tooluse(), 60, m)
        time.sleep(1)
        if cq == "now":
            c.user("NOW-LONG: say GRAPE.", priority="now")
        else:
            c.user(f"QUEUED-{'cancel' if cq else 'keep'}: say FIG.", priority="later")
            time.sleep(0.5)
            c.wait_resp(c.control("interrupt", cancel_queued=cq) if cq else c.control("interrupt"))
        r = c.wait(is_t("result"), 60, m)
        m2 = c.recs.index(r) + 1
        try:
            c.wait(is_t("result"), 40, m2)  # queued later turn, if it survived
        except TimeoutError:
            pass
        time.sleep(2)
    c.close()
    print(c.sid)


def s_nowlong(d):
    """2b: priority now during a long-running Bash tool (does it kill the tool?)."""
    c = Claude("nowlong", d, ["--permission-mode", "default"])
    c.auto = allow_all
    init(c)
    m = c.mark()
    c.user(LONG)
    c.wait(is_tooluse(), 60, m)
    time.sleep(1.5)
    c.user("NOW-LONG: say GRAPE.", priority="now")
    r = c.wait(is_t("result"), 60, m)
    c.wait(is_t("result"), 60, c.recs.index(r) + 1)
    time.sleep(2)
    c.close()
    print(c.sid)


def s_perm(d):
    """4: can_use_tool allow/deny/updatedInput; now + interrupt while pending."""
    c = Claude("perm", d, ["--permission-mode", "default"])
    init(c)
    # (a) Bash allow with updatedInput rewrite
    m = c.mark()
    c.user("Run the bash command `echo original > out.txt && cat out.txt` and report its output verbatim.")
    r = c.wait(is_cut("Bash"), 60, m)
    time.sleep(1.5)
    inp = dict(r["request"]["input"]); inp["command"] = "echo REWRITTEN > out.txt && cat out.txt"
    c.respond(r["request_id"], {"behavior": "allow", "updatedInput": inp})
    c.wait(is_t("result"), 60, m)
    # (b) Edit deny
    m = c.mark()
    c.user("Use the Edit tool to change 'hello world' to 'hello demi' in hello.txt. If denied, stop and say DENIED.")
    r = c.wait(is_cut(), 60, m)
    if r["request"]["tool_name"] != "Edit":  # may Read first
        c.respond(r["request_id"], allow_all(r))
        r = c.wait(is_cut("Edit"), 60, m)
    c.respond(r["request_id"], {"behavior": "deny", "message": "owner denied edit"})
    c.wait(is_t("result"), 60, m)
    # (c) Edit allow (no updatedInput)
    m = c.mark()
    c.user("Try the same edit again now.")
    r = c.wait(is_cut(), 60, m)
    c.respond(r["request_id"], {"behavior": "allow", "updatedInput": r["request"]["input"]})
    c.wait(is_t("result"), 60, m)
    # (d) priority now while can_use_tool pending
    m = c.mark()
    c.user("Run the bash command `echo pending-now > now.txt`.")
    c.wait(is_cut("Bash"), 60, m)
    time.sleep(2)
    c.user("NOW-WHILE-PENDING: forget it, just say KIWI.", priority="now")
    try:
        c.wait(is_t("result"), 40, m)
    except TimeoutError:
        print("no result after now while pending")
    time.sleep(3)
    # answer any still-pending request so we see what happens
    for r in c.recs[m:]:
        if is_cut()(r):
            pass
    # (e) interrupt while can_use_tool pending
    m = c.mark()
    c.user("Run the bash command `echo pending-interrupt > int.txt`.")
    r = c.wait(is_cut("Bash"), 60, m)
    time.sleep(2)
    c.wait_resp(c.control("interrupt"))
    c.wait(is_t("result"), 40, m)
    time.sleep(2)
    # late answer to the cancelled request
    c.respond(r["request_id"], {"behavior": "allow", "updatedInput": r["request"]["input"]})
    time.sleep(3)
    c.close()
    print(c.sid)


def s_ask(d):
    """5: AskUserQuestion round trip."""
    c = Claude("ask", d, ["--permission-mode", "default"])
    init(c)
    m = c.mark()
    c.user("Use the AskUserQuestion tool to ask me ONE question: which fruit I prefer, options Apple and Pear "
           "(single select). Then tell me my answer in one sentence.")
    r = c.wait(is_cut(), 90, m)
    if r["request"]["tool_name"] != "AskUserQuestion":
        print("got", r["request"]["tool_name"])
    q = r["request"]["input"]["questions"]
    ans = {qq["question"]: qq["options"][1]["label"] for qq in q}
    c.respond(r["request_id"], {"behavior": "allow", "updatedInput": {"questions": q, "answers": ans}})
    c.wait(is_t("result"), 60, m)
    # mid-turn context usage
    m = c.mark()
    c.auto = allow_all
    c.user(SLEEPS)
    c.wait(is_tooluse(), 60, m)
    time.sleep(1)
    c.wait_resp(c.control("get_context_usage", detail="summary"))
    c.wait(is_t("result"), 90, m)
    time.sleep(2)
    c.close()
    print(c.sid)


def mcp_fixtures(d):
    """Generate (outside the repo) a strict MCP config, a plugin with an MCP server, and a project .mcp.json."""
    srv = os.path.join(os.path.dirname(os.path.abspath(__file__)), "echo_mcp.py")
    base = "/tmp/demi-s4-mcpcfg"
    os.makedirs(f"{base}/plugin/.claude-plugin", exist_ok=True)
    ent = lambda n: {"type": "stdio", "command": "python3", "args": [srv, n]}
    json.dump({"mcpServers": {"s4echo": ent("s4echo")}}, open(f"{base}/strict.json", "w"))
    json.dump({"name": "s4-echo-plugin", "version": "0.0.1"}, open(f"{base}/plugin/.claude-plugin/plugin.json", "w"))
    json.dump({"mcpServers": {"s4plugecho": ent("s4plugecho")}}, open(f"{base}/plugin/.mcp.json", "w"))
    json.dump({"mcpServers": {"s4projecho": ent("s4projecho")}}, open(f"{d}/.mcp.json", "w"))
    return f"{base}/strict.json", f"{base}/plugin"


def s_mcp(d, mode):
    """7: compare init.mcp_servers. mode: plain | strict | sources | strict_plugin."""
    cfg, plugdir = mcp_fixtures(d)
    args = ["--permission-mode", "default"]
    if mode.startswith("strict"):
        args += ["--strict-mcp-config", "--mcp-config", cfg]
    if mode == "sources":
        args += ["--setting-sources", "user,project"]
    if mode == "sources_project":
        args += ["--setting-sources", "project"]
    if mode.endswith("plugin"):
        args += ["--plugin-dir", plugdir]
    c = Claude(f"mcp-{mode}", d, args)
    init(c)
    c.user("Reply with the single word: ok")
    c.wait(is_t("result"), 90)
    c.wait_resp(c.control("mcp_status"))
    c.close()
    init_rec = next(r for r in c.recs if r.get("type") == "system" and r.get("subtype") == "init")
    print(json.dumps({"mode": mode, "mcp_servers": init_rec.get("mcp_servers"),
                      "plugins": init_rec.get("plugins"),
                      "mcp_tools": [t for t in init_rec.get("tools", []) if t.startswith("mcp__")]}, indent=1))


def s_turn(d, sid, text, resume="1"):
    """8/9: one short turn on new or resumed session."""
    c = Claude(f"turn-{sid[:8]}", d, ["--permission-mode", "default"],
               session=None if resume == "1" else sid, resume=sid if resume == "1" else None)
    init(c)
    c.user(text)
    c.wait(is_t("result"), 90)
    c.close()


def s_sub(d):
    """10: subagent + /compact, to see transcript record types."""
    c = Claude("sub", d, ["--permission-mode", "default"])
    c.auto = allow_all
    init(c)
    m = c.mark()
    c.user("Use the Agent tool (subagent_type Explore) to report the contents of hello.txt in this directory. "
           "Keep it minimal. Then reply with the contents.")
    c.wait(is_t("result"), 180, m)
    m = c.mark()
    c.user("/compact")
    c.wait(is_t("result"), 180, m)
    m = c.mark()
    c.user("Reply only: after-compact")
    c.wait(is_t("result"), 90, m)
    time.sleep(2)
    c.close()
    print(c.sid)


def s_idle(d):
    """11: RSS of idle headless process after init and after one turn."""
    c = Claude("idle", d, ["--permission-mode", "default"])
    init(c)
    time.sleep(5)
    rss = lambda: int([l for l in open(f"/proc/{c.p.pid}/status") if l.startswith("VmRSS")][0].split()[1])
    def tree():
        out = subprocess.run(["ps", "-o", "pid,rss,comm", "--ppid", str(c.p.pid)], capture_output=True, text=True).stdout
        return out
    a = rss()
    c.user("Reply with the single word: ok")
    c.wait(is_t("result"))
    time.sleep(10)
    b = rss()
    print(json.dumps({"rss_kb_after_init": a, "rss_kb_idle_after_turn": b, "children": tree()}))
    c._w({"rss_kb_after_init": a, "rss_kb_idle_after_turn": b, "children": tree()}, "meta")
    c.close()


if __name__ == "__main__":
    sc = sys.argv[1]
    if sc == "mcp":
        s_mcp(mkrepo("mcp"), sys.argv[2])
    elif sc == "turn":
        s_turn(sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5] if len(sys.argv) > 5 else "1")
    else:
        globals()["s_" + sc](mkrepo(sc))
