#!/usr/bin/env node
// Fake Pi-RPC-like child. LF-delimited JSON on stdin/stdout. No model calls.
// - {"type":"prompt"}: emits one ~2 MB record (first prompt only), then ~50
//   message_update text_delta events over ~5 s (one containing U+2028), then agent_settled.
// - {"type":"get_state","id":X}: response record echoing id.
// - stdin EOF: orderly shutdown, exit 0.
import { createHash } from 'node:crypto';
import { spawn } from 'node:child_process';
import { bigData, SEP_TEXT } from './fixture.mjs';

const DELTAS = Number(process.env.FAKE_DELTAS ?? 50);
const INTERVAL = Number(process.env.FAKE_INTERVAL_MS ?? 100);
let streaming = false;
let bigSent = false;
let messageCount = 0;

const out = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');


function runPrompt(id) {
  streaming = true;
  out({ type: 'response', command: 'prompt', id, success: true, data: { disposition: 'started' } });
  if (!bigSent) {
    bigSent = true;
    const data = bigData();
    out({ type: 'big_blob', sha256: createHash('sha256').update(data).digest('hex'), data });
  }
  let i = 0;
  const t = setInterval(() => {
    const delta = i === 7 ? SEP_TEXT : `tok${i} `;
    out({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta, i } });
    if (++i >= DELTAS) {
      clearInterval(t);
      streaming = false;
      messageCount += 2;
      out({ type: 'agent_end' });
      out({ type: 'agent_settled' });
    }
  }, INTERVAL);
}

function handle(line) {
  let cmd;
  try { cmd = JSON.parse(line); } catch {
    out({ type: 'response', success: false, error: 'bad json' });
    return;
  }
  if (cmd.type === 'prompt') runPrompt(cmd.id);
  else if (cmd.type === 'spawn_grandchild') { // like Pi's bash tool: a grandchild in our process group
    const g = spawn('sleep', ['300'], { stdio: 'ignore' });
    out({ type: 'response', command: 'spawn_grandchild', id: cmd.id, success: true, data: { pid: g.pid } });
  } else if (cmd.type === 'get_state') {
    out({ type: 'response', command: 'get_state', id: cmd.id, success: true,
      data: { isStreaming: streaming, messageCount, sessionFile: '/fake/session.jsonl', pid: process.pid } });
  } else out({ type: 'response', command: cmd.type, id: cmd.id, success: false, error: 'unknown command' });
}

// Strict LF framing on raw bytes (not readline).
let pending = [];
process.stdin.on('data', (chunk) => {
  let start = 0, nl;
  while ((nl = chunk.indexOf(0x0a, start)) !== -1) {
    pending.push(chunk.subarray(start, nl));
    handle(Buffer.concat(pending).toString('utf8'));
    pending = [];
    start = nl + 1;
  }
  if (start < chunk.length) pending.push(chunk.subarray(start));
});
process.stdin.on('end', () => {
  process.stderr.write('fake-harness: stdin EOF, orderly shutdown\n');
  // Let stdout flush, then exit 0.
  process.stdout.write('', () => process.exit(0));
});
process.stderr.write(`fake-harness: started pid=${process.pid}\n`);
