"""Q3 extra: choose 'Type something.' to get the follow-up `input` dialog, and a multi-select question."""
import json, os, sys
sys.path.insert(0, os.path.dirname(__file__))
from pirpc import Pi, MODEL

OUT = "/tmp/demi-spikes/s3/q3-input"
REPO = "/tmp/demi-spikes/s3/repo"
ASK = os.path.expanduser("~/.pi/agent/npm/node_modules/@juicesharp/rpiv-ask-user-question")
os.makedirs(OUT, exist_ok=True)
pi = Pi(["--no-extensions", "--extension", ASK, "--session", f"{OUT}/s.jsonl", *MODEL], REPO, f"{OUT}/input.log")
dlg = lambda x: x.get("type") == "extension_ui_request" and x.get("method") in ("select", "input", "confirm", "editor")

i = len(pi.records)
pi.call({"type": "prompt", "message": "Call ask_user_question once with one single-choice question 'Which color?' options 'red','blue'. Then reply with the answer only."})
j, req = pi.wait_for(dlg, 120, i)
print("select:", json.dumps(req))
pi.send({"type": "extension_ui_response", "id": req["id"], "value": req["options"][-1]})
j, req = pi.wait_for(dlg, 60, j + 1)
print("input:", json.dumps(req))
pi.send({"type": "extension_ui_response", "id": req["id"], "value": "green"})
pi.wait_for(lambda x: x.get("type") == "agent_settled", 120, i)
for t, r in pi.records[i:]:
    if r.get("type") == "tool_execution_end":
        print("tool_end:", json.dumps(r["result"])[:300])

i = len(pi.records)
pi.call({"type": "prompt", "message": "Call ask_user_question once with one MULTI-select question (multiSelect true) 'Which fruits?' options 'apple','pear','plum'. Then reply with the answer only."})
j, req = pi.wait_for(dlg, 120, i)
print("multi:", json.dumps(req))
pi.send({"type": "extension_ui_response", "id": req["id"], "value": "1,3"})
pi.wait_for(lambda x: x.get("type") == "agent_settled", 120, i)
for t, r in pi.records[i:]:
    if r.get("type") == "tool_execution_end":
        print("tool_end:", json.dumps(r["result"])[:300])
print("exit", pi.close())
