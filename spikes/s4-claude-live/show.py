#!/usr/bin/env python3
"""Compact viewer for S4 raw logs: drops stream_event deltas, truncates records."""
import json, sys
w = int(sys.argv[2]) if len(sys.argv) > 2 else 400
for l in open(sys.argv[1]):
    r = json.loads(l); rec = r['rec']
    if isinstance(rec, dict) and rec.get('type') == 'stream_event':
        e = rec['event']; t = e.get('type')
        if t in ('content_block_start',):
            print(r['t'], 'SE', t, json.dumps(e.get('content_block'))[:150])
        continue
    if isinstance(rec, dict) and rec.get('type') == 'system' and rec.get('subtype') == 'init':
        print(r['t'], r['dir'], 'system/init (elided)'); continue
    print(r['t'], r['dir'], json.dumps(rec)[:w])
