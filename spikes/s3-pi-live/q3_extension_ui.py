"""Q3: extension_ui_request dialogs via ask_user_question (live model).

Usage: python3 q3_extension_ui.py [default|noext_ask]
"""
import json, os, sys, time
sys.path.insert(0, os.path.dirname(__file__))
from pirpc import Pi, MODEL, compact_types

MODE = sys.argv[1] if len(sys.argv) > 1 else "default"
OUT = f"/tmp/demi-spikes/s3/q3-{MODE}"
REPO = "/tmp/demi-spikes/s3/repo"
ASK = os.path.expanduser("~/.pi/agent/npm/node_modules/@juicesharp/rpiv-ask-user-question")
os.makedirs(OUT, exist_ok=True)
EXT = [] if MODE == "default" else ["--no-extensions", "--extension", ASK]
ASKQ = ("Call the ask_user_question tool exactly once to ask me one single-choice question: "
        "'Which color?' with options 'red' and 'blue'. Then reply with the chosen color only.")


def is_dialog(x):
    return x.get("type") == "extension_ui_request" and x.get("method") in ("select", "input", "confirm", "editor")


def start(name):
    return Pi([*EXT, "--session", f"{OUT}/sessions/{name}.jsonl", *MODEL], REPO, f"{OUT}/{name}.log")


def print_ui(pi, i=0):
    for t, r in pi.records[i:]:
        if r.get("type") == "extension_ui_request":
            print(f"   {t:.2f} UI", json.dumps(r)[:400])


print("== 3a: answer select")
pi = start("a")
i = len(pi.records)
pi.call({"type": "prompt", "message": ASKQ})
_, req = pi.wait_for(is_dialog, 120, i)
print("   dialog:", json.dumps(req))
time.sleep(1)
print("   get_state while pending:", {k: pi.call({"type": "get_state"})["data"][k] for k in ("isStreaming", "pendingMessageCount")})
pi.send({"type": "extension_ui_response", "id": req["id"], "value": req["options"][1] if req.get("options") else "blue"})
pi.wait_for(lambda x: x.get("type") == "agent_settled", 120, i)
for t, r in pi.records[i:]:
    if r.get("type") == "tool_execution_end":
        print("   tool_end", json.dumps(r)[:500])
    if r.get("type") == "message_end" and r["message"]["role"] == "assistant":
        print("   assistant", json.dumps(r["message"].get("content"))[:200])
print_ui(pi, i)
# unknown id response: silently ignored?
n = len(pi.records)
pi.send({"type": "extension_ui_response", "id": "no-such-id", "cancelled": True})
time.sleep(1)
print("   records after unknown-id response:", len(pi.records) - n)

print("== 3b: abort while dialog pending")
i = len(pi.records)
pi.call({"type": "prompt", "message": ASKQ})
_, req = pi.wait_for(is_dialog, 120, i)
print("   dialog id", req["id"])
t0 = time.time()
aid = pi.send({"type": "abort"})
try:
    j, r = pi.wait_for(lambda x: x.get("type") == "response" and x.get("id") == aid, 20, i)
    print(f"   abort responded after {time.time()-t0:.2f}s")
except TimeoutError:
    print(f"   abort NOT answered after 20s; state isStreaming? (get_state)")
    print("   ", {k: pi.call({"type": "get_state"})["data"][k] for k in ("isStreaming", "pendingMessageCount")})
    print("   now cancelling the dialog via extension_ui_response cancelled:true")
    pi.send({"type": "extension_ui_response", "id": req["id"], "cancelled": True})
    j, r = pi.wait_for(lambda x: x.get("type") == "response" and x.get("id") == aid, 60, i)
    print(f"   abort responded after {time.time()-t0:.2f}s total")
pi.wait_for(lambda x: x.get("type") == "agent_settled", 60, i)
time.sleep(1)
for row in compact_types(pi, i):
    print("    ", row)
for t, r in pi.records[i:]:
    if r.get("type") in ("tool_execution_end", "agent_settled"):
        print("   ", r.get("type"), json.dumps(r)[:400])
# late response to an already-resolved dialog
n = len(pi.records)
pi.send({"type": "extension_ui_response", "id": req["id"], "value": "red"})
time.sleep(1)
print("   records after late response:", len(pi.records) - n)
print("   exit", pi.close())

print("== 3c: close stdin while dialog pending")
pi = start("c")
i = len(pi.records)
pi.call({"type": "prompt", "message": ASKQ})
_, req = pi.wait_for(is_dialog, 120, i)
t0 = time.time()
pi.proc.stdin.close()
try:
    pi.proc.wait(30)
    print(f"   exited rc={pi.proc.returncode} after {time.time()-t0:.2f}s")
except Exception:
    print("   still alive 30s after stdin close; sending SIGTERM")
    pi.proc.terminate()
    pi.proc.wait(10)
    print(f"   rc={pi.proc.returncode}")
time.sleep(0.5)
for row in compact_types(pi, i)[-12:]:
    print("    ", row)
sf = f"{OUT}/sessions/c.jsonl"
if os.path.exists(sf):
    for line in open(sf):
        e = json.loads(line)
        m = e.get("message") or {}
        print("    file:", e.get("type"), m.get("role"), m.get("stopReason"), str(m.get("content"))[:120])
