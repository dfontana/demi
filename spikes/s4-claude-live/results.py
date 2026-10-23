#!/usr/bin/env python3
"""Print result records and unusual system records from an S4 raw log."""
import json, sys
SKIP = ('init', 'status', 'hook_started', 'hook_response', 'thinking_tokens', 'session_state_changed')
for l in open(sys.argv[1]):
    r = json.loads(l); rec = r['rec']
    if not isinstance(rec, dict):
        continue
    if rec.get('type') == 'result':
        print(r['t'], 'RESULT', {k: rec.get(k) for k in ('subtype', 'stop_reason', 'terminal_reason', 'num_turns', 'result',
              'user_message_uuids', 'queued_turn_count', 'is_error', 'permission_denials')})
    elif rec.get('type') == 'system' and rec.get('subtype') not in SKIP:
        print(r['t'], json.dumps(rec)[:500])
    elif rec.get('type') == 'system' and rec.get('subtype') == 'session_state_changed':
        print(r['t'], 'STATE', rec['state'])
    elif rec.get('type') in ('control_cancel_request',):
        print(r['t'], r['dir'], json.dumps(rec))
