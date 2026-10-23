"""Q3 (startup noise) + Q7 (idle RSS): default extensions vs --no-extensions. No model calls."""
import json, os, sys, time
sys.path.insert(0, os.path.dirname(__file__))
from pirpc import Pi, MODEL

OUT = "/tmp/demi-spikes/s3/q37"
REPO = "/tmp/demi-spikes/s3/repo"
ASK = os.path.expanduser("~/.pi/agent/npm/node_modules/@juicesharp/rpiv-ask-user-question")
os.makedirs(OUT, exist_ok=True)


def tree_rss(pid):
    """Sum VmRSS of pid and descendants (kB)."""
    total, todo, seen = 0, [pid], []
    while todo:
        p = todo.pop()
        seen.append(p)
        try:
            for line in open(f"/proc/{p}/status"):
                if line.startswith("VmRSS:"):
                    total += int(line.split()[1])
            kids = open(f"/proc/{p}/task/{p}/children").read().split()
            todo += [int(k) for k in kids]
        except FileNotFoundError:
            pass
    return total, seen


def run(name, args, settle=15):
    t = time.time()
    pi = Pi([*args, "--session", f"{OUT}/sessions/{name}.jsonl", *MODEL], REPO, f"{OUT}/{name}.log")
    st = pi.call({"type": "get_state"}, timeout=60)
    ready = time.time() - t
    time.sleep(settle)
    rss, pids = tree_rss(pi.proc.pid)
    cmds = pi.call({"type": "get_commands"})["data"]
    out = [r for _, r in pi.records if r.get("type") != "response"]
    print(f"== {name}: get_state ready in {ready:.2f}s; idle RSS(tree)={rss/1024:.1f} MiB pids={pids}")
    print(f"   commands: {len(cmds.get('commands', []))}")
    for r in out:
        print("   OUT", json.dumps(r)[:260])
    pi.close()
    errs = [json.loads(l)["rec"] for l in open(f"{OUT}/{name}.log") if json.loads(l)["dir"] == "err"]
    for e in errs:
        print("   ERR", e[:260])
    return rss


a = run("default", [])
b = run("noext", ["--no-extensions"])
c = run("noext_ask", ["--no-extensions", "--extension", ASK])
d = run("default_headless_env", [], 5) if os.environ.get("ALSO_ENV") else None
