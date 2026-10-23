"""Q4/Q5 RPC phases. Usage: q45_rpc.py seed|verify <session-file> <session-dir> <log>"""
import json, os, sys
sys.path.insert(0, os.path.dirname(__file__))
from pirpc import Pi, MODEL

mode, sf, sd, log = sys.argv[1:5]
REPO = "/tmp/demi-spikes/s3/repo"
pi = Pi(["--session", sf, "--session-dir", sd, *MODEL], REPO, log)
st = pi.call({"type": "get_state"})["data"]
print(f"[{mode}] sessionFile={st['sessionFile']} sessionId={st['sessionId']} messageCount={st['messageCount']}")
if mode == "seed":
    i = len(pi.records)
    pi.call({"type": "prompt", "message": "Remember the codeword PINEAPPLE. Reply with exactly: ok"})
    pi.wait_for(lambda x: x.get("type") == "agent_settled", 120, i)
    print("[seed] settled")
else:
    msgs = pi.call({"type": "get_messages"})["data"]["messages"]
    for m in msgs:
        c = m.get("content")
        txt = c if isinstance(c, str) else " | ".join(b.get("text", b.get("type")) for b in (c or []))
        print(f"   {m['role']:<10} {txt[:100]!r}")
    i = len(pi.records)
    pi.call({"type": "prompt", "message": "Headless again. What was the codeword, and what did I ask you while attached? One line."})
    pi.wait_for(lambda x: x.get("type") == "agent_settled", 120, i)
    for _, r in pi.records[i:]:
        if r.get("type") == "message_end" and r["message"]["role"] == "assistant":
            print("   reply:", json.dumps(r["message"]["content"])[:300])
print(f"[{mode}] exit", pi.close())
