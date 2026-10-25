import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, readFile, rm, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import bridge from './index.ts';

test('trace every switch in order, without writing any Pi configuration', async () => {
  const dir = await mkdtemp(join(tmpdir(), 'demi-bridge-'));
  const old = process.env.DEMI_SESSION_TRACE;
  const oldOwner = process.env.DEMI_SESSION_TRACE_OWNER;
  delete process.env.DEMI_SESSION_TRACE_OWNER;
  try {
    process.env.DEMI_SESSION_TRACE = join(dir, 'trace.jsonl');
    const handlers = new Map();
    bridge({ on: (name, handler) => handlers.set(name, handler) });
    let file = '/sessions/original.jsonl';
    const ctx = { sessionManager: { getSessionFile: () => file } };
    const start = (reason, previousSessionFile) => handlers.get('session_start')({ reason, previousSessionFile }, ctx);
    await start('startup');
    await handlers.get('session_shutdown')({ reason: 'fork' }, ctx);
    file = '/outside/clone\nname.jsonl';
    await start('fork', '/sessions/original.jsonl');
    file = '/outside/empty.jsonl';
    await start('new', '/outside/clone\nname.jsonl');
    const text = await readFile(process.env.DEMI_SESSION_TRACE, 'utf8');
    const records = text.trimEnd().split('\n').map(JSON.parse);
    assert.equal(records.length, 4);
    assert.deepEqual(records.map(r => r.event), ['session_start', 'session_shutdown', 'session_start', 'session_start']);
    assert.equal(records[2].sessionFile, '/outside/clone\nname.jsonl');
    assert.equal(records[3].reason, 'new');
    assert.equal((await stat(process.env.DEMI_SESSION_TRACE)).mode & 0o777, 0o600);
  } finally {
    if (old === undefined) delete process.env.DEMI_SESSION_TRACE; else process.env.DEMI_SESSION_TRACE = old;
    if (oldOwner === undefined) delete process.env.DEMI_SESSION_TRACE_OWNER; else process.env.DEMI_SESSION_TRACE_OWNER = oldOwner;
    await rm(dir, { recursive: true, force: true });
  }
});

test('inherited trace cannot be polluted by a nested Pi process', () => {
  const old = process.env.DEMI_SESSION_TRACE;
  const oldOwner = process.env.DEMI_SESSION_TRACE_OWNER;
  process.env.DEMI_SESSION_TRACE = '/must/not/be/written';
  process.env.DEMI_SESSION_TRACE_OWNER = String(process.pid + 1);
  try { bridge({ on() { assert.fail('child must not register trace handlers'); } }); }
  finally {
    if (old === undefined) delete process.env.DEMI_SESSION_TRACE; else process.env.DEMI_SESSION_TRACE = old;
    if (oldOwner === undefined) delete process.env.DEMI_SESSION_TRACE_OWNER; else process.env.DEMI_SESSION_TRACE_OWNER = oldOwner;
  }
});

test('headless hook registers nothing without a trace path', () => {
  const old = process.env.DEMI_SESSION_TRACE;
  delete process.env.DEMI_SESSION_TRACE;
  try { bridge({ on() { assert.fail('no trace requested'); } }); }
  finally { if (old !== undefined) process.env.DEMI_SESSION_TRACE = old; }
});
