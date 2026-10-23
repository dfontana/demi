"""Turn a pirpc.py raw log into a scrubbed fixture.

Usage: python3 -I scrub_fixture.py <raw.log> <fixture.jsonl>
Output: one JSON per line {"t","dir","rec"} with dir in/out (stderr kept, scrubbed).
Scrubs: home dir -> /home/user, hostname, system-prompt message bodies (they embed the
owner's AGENTS.md/skills), get_commands payloads, and model/encrypted reasoning blobs.
"""
import json, os, re, socket, sys

HOME = os.path.expanduser("~")
HOST = socket.gethostname()
src, dst = sys.argv[1:3]


def scrub_msg(m):
    if isinstance(m, dict) and m.get("role") == "system":
        return {"role": "system", "content": "", "sections": "[scrubbed: system prompt]"}
    return m


def walk(x):
    if isinstance(x, dict):
        if x.get("role") == "system":
            return scrub_msg(x)
        out = {}
        for k, v in x.items():
            if k in ("encrypted_content", "thinkingSignature", "textSignature"):
                out[k] = "[scrubbed]"
            else:
                out[k] = walk(v)
        return out
    if isinstance(x, list):
        return [walk(v) for v in x]
    if isinstance(x, str):
        return x.replace(HOME, "/home/user").replace(HOST, "host")
    return x


with open(src) as f, open(dst, "w") as o:
    for line in f:
        r = json.loads(line)
        if r["dir"] == "meta":
            r["rec"] = walk(r["rec"])
        rec = r["rec"]
        if isinstance(rec, dict) and rec.get("command") == "get_commands" and "data" in rec:
            rec["data"] = "[scrubbed: owner's command list]"
        r["rec"] = walk(rec)
        o.write(json.dumps(r, ensure_ascii=False) + "\n")
text = open(dst).read()
for needle in (HOME, HOST, "Bearer ", "access_token", "refresh_token"):
    assert needle not in text, f"leak: {needle!r} in {dst}"
assert not re.search(r"\bsk-[A-Za-z0-9_-]{16,}", text), f"api-key-like string in {dst}"
print("ok", dst, len(text), "bytes")
