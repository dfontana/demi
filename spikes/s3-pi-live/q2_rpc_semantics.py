"""Q2: prompt/steer/follow_up/abort/clear_queue/get_session_stats semantics (live model)."""
import json, os, sys, time
sys.path.insert(0, os.path.dirname(__file__))
from pirpc import Pi, MODEL, compact_types

OUT = "/tmp/demi-spikes/s3/q2"
REPO = "/tmp/demi-spikes/s3/repo"
os.makedirs(OUT, exist_ok=True)
SLOW = "Use the bash tool to run exactly `sleep 8; echo slept` and then reply with one word: done."

pi = Pi(["--session", f"{OUT}/sessions/q2.jsonl", "--no-extensions", *MODEL], REPO, f"{OUT}/q2.log")


def show(label, r):
    print(f"{label}: {json.dumps({k: r.get(k) for k in ('success', 'data', 'error')})}")


def settled(i, t=180):
    return pi.wait_for(lambda x: x.get("type") == "agent_settled", t, i)


def tool_running(i, t=90):
    return pi.wait_for(lambda x: x.get("type") == "tool_execution_start", t, i)


def dump(i, label):
    print(f"--- events {label}")
    for row in compact_types(pi, i):
        print("   ", row)


print("== 2a: idle behaviours")
i = len(pi.records)
show("idle steer", pi.call({"type": "steer", "message": "Idle steer: reply with exactly: S1"}))
time.sleep(4)
show("idle get_state", {"data": {k: pi.call({"type": "get_state"})["data"][k] for k in ("isStreaming", "pendingMessageCount", "messageCount")}})
show("idle follow_up", pi.call({"type": "follow_up", "message": "Idle follow-up: reply with exactly: F1"}))
time.sleep(4)
show("idle get_state", {"data": {k: pi.call({"type": "get_state"})["data"][k] for k in ("isStreaming", "pendingMessageCount", "messageCount")}})
show("idle prompt streamingBehavior=steer", pi.call({"type": "prompt", "message": "Reply with exactly: P1", "streamingBehavior": "steer"}))
settled(i)
time.sleep(1)
dump(i, "2a")
show("bad streamingBehavior idle", pi.call({"type": "prompt", "message": "Reply with exactly: P2", "streamingBehavior": "now"}))
try:
    settled(len(pi.records) - 1, 60)
except Exception as e:
    print("no settle:", e)

print("== 2b: busy prompt + queueing + stats mid-turn")
i = len(pi.records)
show("prompt slow", pi.call({"type": "prompt", "message": SLOW}))
tool_running(i)
show("busy prompt (no streamingBehavior)", pi.call({"type": "prompt", "message": "Reply: X"}))
show("busy prompt streamingBehavior=now", pi.call({"type": "prompt", "message": "Reply: X", "streamingBehavior": "now"}))
show("busy prompt streamingBehavior=followUp", pi.call({"type": "prompt", "message": "Queued follow-up via prompt: reply with exactly: F2", "streamingBehavior": "followUp"}))
show("busy steer", pi.call({"type": "steer", "message": "Steer: after the tool finishes, also say S2."}))
show("busy follow_up", pi.call({"type": "follow_up", "message": "Follow-up: reply with exactly: F3"}))
show("busy get_state", pi.call({"type": "get_state"}))
t = time.time()
show("busy get_session_stats", pi.call({"type": "get_session_stats"}))
print(f"   stats latency {time.time()-t:.3f}s")
settled(i, 240)
time.sleep(1)
show("idle get_session_stats", pi.call({"type": "get_session_stats"}))
dump(i, "2b")

print("== 2c: clear_queue then abort while tool running")
i = len(pi.records)
show("prompt slow", pi.call({"type": "prompt", "message": SLOW}))
tool_running(i)
show("busy steer", pi.call({"type": "steer", "message": "Steer to be cleared"}))
show("busy follow_up", pi.call({"type": "follow_up", "message": "Follow-up to be cleared"}))
show("clear_queue", pi.call({"type": "clear_queue"}))
t = time.time()
show("abort", pi.call({"type": "abort"}))
print(f"   abort latency {time.time()-t:.3f}s")
settled(i, 60)
time.sleep(2)
dump(i, "2c")

print("== 2d: abort without clear_queue (queued follow-up survives?)")
i = len(pi.records)
show("prompt slow", pi.call({"type": "prompt", "message": SLOW}))
tool_running(i)
show("busy follow_up", pi.call({"type": "follow_up", "message": "Surviving follow-up: reply with exactly: F4"}))
show("abort", pi.call({"type": "abort"}))
try:
    settled(i, 120)
    time.sleep(8)
except Exception as e:
    print("settle wait:", e)
dump(i, "2d")
show("final get_state", pi.call({"type": "get_state"}))
print("exit", pi.close())
