"""Q6: one short turn, then idle ~5.5 min; look for `usage` (cache_warm) entries in the session file."""
import json, os, sys, time
sys.path.insert(0, os.path.dirname(__file__))
from pirpc import Pi, MODEL

OUT = "/tmp/demi-spikes/s3/q6"
REPO = "/tmp/demi-spikes/s3/repo"
os.makedirs(OUT, exist_ok=True)
sf = f"{OUT}/sessions/idle.jsonl"
pi = Pi(["--session", sf, *MODEL], REPO, f"{OUT}/q6.log")  # default extensions, owner's global settings
i = len(pi.records)
pi.call({"type": "prompt", "message": "Reply with exactly: ok"})
pi.wait_for(lambda x: x.get("type") == "agent_settled", 120, i)
n = len(pi.records)
time.sleep(int(os.environ.get("IDLE_SECS", "330")))
print("records emitted while idle:", [r.get("type") for _, r in pi.records[n:]])
stats = pi.call({"type": "get_session_stats"})["data"]
print("stats tokens:", stats["tokens"], "cost:", stats["cost"])
pi.close()
kinds = [json.loads(l) for l in open(sf)]
print("entry types:", [e["type"] for e in kinds])
print("usage entries:", [e for e in kinds if e["type"] == "usage"])
