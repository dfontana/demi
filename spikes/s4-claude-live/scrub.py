#!/usr/bin/env python3
"""Scrub S4 raw logs / transcripts into committed fixtures (pending owner review).

usage: scrub.py stream <raw-driver-log> <out.jsonl>      # drive.py log -> {"dir","t","rec"} lines
       scrub.py transcript <session.jsonl> <out.jsonl>   # ~/.claude/projects JSONL -> scrubbed copy
Redacts: home paths, account email/org, MCP connector ids, thinking signatures, messaging sockets,
system-prompt blobs; trims bulky lists (commands/models/skills/gridRows).
"""
import json, re, sys

HOME = re.compile(r"/home/[A-Za-z0-9_.-]+")
EMAIL = re.compile(r"[A-Za-z0-9_.+-]+@[A-Za-z0-9-]+\.[A-Za-z0-9.]+")
SUBS = [(re.compile(r"mcpsrv_[A-Za-z0-9]+"), "mcpsrv_REDACTED"),
        (re.compile(r"/run/user/\d+/cc-socks/\d+\.sock"), "/run/user/UID/cc-socks/PID.sock")]
DROP_KEYS = {"signature": "<redacted>", "account": {"redacted": True}, "organization": "<redacted>",
             "email": "<redacted>", "userID": "<redacted>", "machineID": "<redacted>"}
TRIM = {"commands", "models", "agents", "available_output_styles", "slash_commands", "skills", "gridRows",
        "skillFrontmatter", "tools", "plugins", "memoryFiles", "mcpTools", "tips", "behaviors"}
ELIDE_ATTACHMENTS = {"prompt_snapshot", "skill_listing", "instructions", "session_context", "environment",
                     "credential_org", "mcp_instructions_delta", "deferred_tools_delta", "agent_listing_delta"}
DROP_TRANSCRIPT_TYPES = {"api-request-blob", "api-request-shape", "api-request"}  # full prompts; not needed to hydrate


def s(v):
    if isinstance(v, str):
        v = HOME.sub("/home/USER", v)
        v = EMAIL.sub("user@example.invalid", v)
        for rx, rep in SUBS:
            v = rx.sub(rep, v)
        return v
    if isinstance(v, list):
        return [s(x) for x in v]
    if isinstance(v, dict):
        out = {}
        for k, x in v.items():
            if k in DROP_KEYS and x not in (None, "", [], {}):
                out[k] = DROP_KEYS[k]
            elif k in TRIM and isinstance(x, list) and len(x) > 3:
                out[k] = s(x[:3]) + [f"<trimmed {len(x) - 3} more>"]
            else:
                out[k] = s(x)
        return out
    return v


def header(src, kind):
    return {"_fixture": {"status": "pending owner review", "kind": kind, "source": src,
                         "claude_code_version": "2.1.310", "model": "haiku (claude-haiku-5-5)",
                         "note": "recorded in a disposable /tmp git repo by spikes/s4-claude-live/drive.py; scrubbed by scrub.py"}}


def main():
    mode, src, dst = sys.argv[1:4]
    lines = [header(src.rsplit("/", 1)[-1], mode)]
    for l in open(src):
        try:
            r = json.loads(l)
        except Exception:
            continue
        if mode == "transcript" and r.get("type") in DROP_TRANSCRIPT_TYPES:
            continue
        if mode == "transcript" and r.get("type") == "attachment" and isinstance(r.get("attachment"), dict) \
                and r["attachment"].get("type") in ELIDE_ATTACHMENTS:
            r["attachment"] = {"type": r["attachment"]["type"], "_elided": True}
            r.pop("rendered", None)
        if mode == "stream" and r.get("dir") == "meta" and isinstance(r["rec"], dict) and "argv" in r["rec"]:
            r["rec"]["argv"] = [a if not a.startswith("/") else s(a) for a in r["rec"]["argv"]]
        lines.append(s(r))
    with open(dst, "w") as f:
        for x in lines:
            f.write(json.dumps(x, ensure_ascii=False) + "\n")


main()
