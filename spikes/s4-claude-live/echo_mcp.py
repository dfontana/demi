#!/usr/bin/env python3
"""Minimal MCP stdio server with one `echo` tool (S4 scoping probe)."""
import json, sys
for line in sys.stdin:
    m = json.loads(line)
    mid, meth = m.get("id"), m.get("method")
    if mid is None:
        continue
    if meth == "initialize":
        res = {"protocolVersion": m["params"].get("protocolVersion", "2025-06-18"),
               "capabilities": {"tools": {}}, "serverInfo": {"name": sys.argv[1] if len(sys.argv) > 1 else "echo", "version": "0"}}
    elif meth == "tools/list":
        res = {"tools": [{"name": "echo", "description": "Echo text back", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}}]}
    elif meth == "tools/call":
        res = {"content": [{"type": "text", "text": m["params"]["arguments"].get("text", "")}]}
    else:
        res = {}
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": mid, "result": res}) + "\n"); sys.stdout.flush()
