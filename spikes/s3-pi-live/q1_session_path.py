"""Q1: fresh session path semantics. Usage: python3 q1_session_path.py"""
import json, os, sys, time
sys.path.insert(0, os.path.dirname(__file__))
from pirpc import Pi, MODEL, compact_types

OUT = "/tmp/demi-spikes/s3/q1"
REPO = "/tmp/demi-spikes/s3/repo"
os.makedirs(OUT, exist_ok=True)


def ls(d):
    res = []
    for root, _, files in os.walk(d):
        for f in files:
            p = os.path.join(root, f)
            res.append((p, os.path.getsize(p)))
    return res


def case(name, args, prompt):
    sd = f"{OUT}/{name}-sessions"
    os.makedirs(sd, exist_ok=True)
    pi = Pi([*args, "--no-extensions", *MODEL], REPO, f"{OUT}/{name}.log")
    st = pi.call({"type": "get_state"})["data"]
    print(f"[{name}] get_state.sessionFile={st.get('sessionFile')} sessionId={st.get('sessionId')}")
    sf = st.get("sessionFile")
    print(f"[{name}] after get_state exists={sf and os.path.exists(sf)} tree={ls(sd)}")
    if prompt:
        i = len(pi.records)
        r = pi.call({"type": "prompt", "message": "Reply with exactly: ok"})
        print(f"[{name}] prompt disposition={r.get('data')}")
        # check file state right after the user message_end event and after agent_end
        pi.wait_for(lambda x: x.get("type") == "message_end" and x["message"]["role"] == "user", 60, i)
        time.sleep(0.05)
        print(f"[{name}] after user message_end exists={os.path.exists(sf)} size={os.path.getsize(sf) if os.path.exists(sf) else None}")
        pi.wait_for(lambda x: x.get("type") == "agent_settled", 120, i)
        print(f"[{name}] after settled size={os.path.getsize(sf) if os.path.exists(sf) else None}")
    rc = pi.close()
    print(f"[{name}] exit={rc} after close exists={sf and os.path.exists(sf)} tree={ls(sd)}")
    if sf and os.path.exists(sf):
        with open(sf) as f:
            for line in f:
                e = json.loads(line)
                print(f"   entry type={e.get('type')} role={(e.get('message') or {}).get('role')} id={e.get('id')}")
    return st


# A: explicit nonexistent path in a nonexistent dir, no prompt
case("a_path_noprompt", ["--session", f"{OUT}/a_path_noprompt-sessions/sub/agent-A.jsonl"], False)
# B: explicit nonexistent path, with prompt
case("b_path_prompt", ["--session", f"{OUT}/b_path_prompt-sessions/agent-B.jsonl"], True)
# C: session-dir + Demi-chosen session id, no prompt then prompt
case("c_dir_id_noprompt", ["--session-dir", f"{OUT}/c_dir_id_noprompt-sessions", "--session-id", "01JDEMIAGENTC0000000000000"], False)
case("d_dir_id_prompt", ["--session-dir", f"{OUT}/d_dir_id_prompt-sessions", "--session-id", "01JDEMIAGENTD0000000000000"], True)
# E: reopen B by path and by id
case("e_reopen_b", ["--session", f"{OUT}/b_path_prompt-sessions/agent-B.jsonl"], False)
