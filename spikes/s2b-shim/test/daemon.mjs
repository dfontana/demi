#!/usr/bin/env node
// Minimal "demid" for the S2 spike.
// Usage: node daemon.mjs <stateDir> [--agent <id>] [--spawn-only]
// Ensures a shim for the agent exists, connects, resumes from the persisted last seq,
// prompts once, then on agent_settled -> get_state -> close_stdin -> wait exit -> ack_exit.
// Output lines (for test.mjs): "EV <seq> <type> <bytes> <sha256-of-line>", "REPLY {...}", "EXIT {...}", "INFO ...".
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const stateDir = path.resolve(args[0]);
const agent = args.includes('--agent') ? args[args.indexOf('--agent') + 1] : 'a1';
const spawnOnly = args.includes('--spawn-only');
const agentDir = path.join(stateDir, 'agents', agent);
const BIN = process.env.SHIM_BIN;
const sockPath = path.join(process.env.DEMI_RUNTIME_DIR, 's', `${agent}.sock`); // short path
const stateFile = path.join(stateDir, `daemon-state-${agent}.json`);
const log = (s) => process.stdout.write(s + '\n');

let state = { lastSeq: 0, prompted: false, settled: false, getStateSent: false, closeSent: false };
try { state = { ...state, ...JSON.parse(fs.readFileSync(stateFile, 'utf8')) }; } catch {}
const save = () => { // atomic replace; a real demid would batch this into SQLite
  fs.writeFileSync(stateFile + '.tmp', JSON.stringify(state));
  fs.renameSync(stateFile + '.tmp', stateFile);
};

const connect = () => new Promise((res, rej) => {
  const s = net.connect(sockPath);
  s.once('connect', () => res(s));
  s.once('error', rej);
});

async function ensureShim() {
  try { return await connect(); } catch {}
  if (fs.existsSync(path.join(agentDir, 'exit.1.json'))) throw new Error('agent exited and shim gone');
  // The Rust shim forks+setsids itself and its foreground parent exits once it is listening.
  const r = spawnSync(BIN, ['--dir', agentDir, '--id', agent, '--launch', '1', '--',
    process.execPath, path.join(here, 'fake-harness.mjs')], { encoding: 'utf8' });
  if (r.status !== 0) throw new Error(`shim failed: ${r.stdout}${r.stderr}`);
  log(`INFO shim ${r.stdout.trim()}`);
  for (let i = 0; i < 100; i++) {
    try { return await connect(); } catch { await new Promise((r) => setTimeout(r, 50)); }
  }
  throw new Error('shim did not come up');
}

const sock = await ensureShim();
if (spawnOnly) { log('INFO spawn-only done'); sock.end(); process.exit(0); }
const req = (o) => sock.write(JSON.stringify(o) + '\n');

log(`INFO resume from=${state.lastSeq + 1}`);
req({ op: 'read', from: state.lastSeq + 1 });
if (!state.prompted) {
  state.prompted = true; save(); // persist intent before the external effect
  req({ op: 'write', line: JSON.stringify({ type: 'prompt', id: 'p-1', message: 'hello' }) });
}
const askState = () => {
  state.getStateSent = true; save();
  req({ op: 'write', line: JSON.stringify({ type: 'get_state', id: 'gs-1' }) });
};
if (state.settled && !state.getStateSent) askState();

function onRecord(seq, lineBuf) {
  if (seq !== state.lastSeq + 1) log(`INFO GAP-OR-DUP expected=${state.lastSeq + 1} got=${seq}`);
  let ev = {};
  try { ev = JSON.parse(lineBuf.toString('utf8')); } catch {}
  const sha = createHash('sha256').update(lineBuf).digest('hex');
  log(`EV ${seq} ${ev.type ?? '?'} ${lineBuf.length} ${sha}`);
  state.lastSeq = seq;
  if (ev.type === 'agent_settled') state.settled = true;
  save();
  if (ev.type === 'agent_settled' && !state.getStateSent) askState();
  if (ev.type === 'response' && ev.id === 'gs-1') {
    log(`GETSTATE ${JSON.stringify(ev)}`);
    if (!state.closeSent) { state.closeSent = true; save(); req({ op: 'close_stdin' }); }
  }
}

function onLine(buf) {
  if (buf[0] === 0x7b) { // '{' => shim reply/notification
    const msg = JSON.parse(buf.toString('utf8'));
    if (msg.event === 'exit') { log(`EXIT ${JSON.stringify(msg)}`); req({ op: 'ack_exit' }); return; }
    log(`REPLY ${JSON.stringify(msg)}`);
    if (msg.op === 'ack_exit' && msg.ok) { sock.end(); process.exit(0); }
    return;
  }
  const tab = buf.indexOf(0x09);
  onRecord(Number(buf.subarray(0, tab).toString()), buf.subarray(tab + 1));
}

let pending = [];
sock.on('data', (chunk) => {
  let start = 0, nl;
  while ((nl = chunk.indexOf(0x0a, start)) !== -1) {
    pending.push(chunk.subarray(start, nl));
    onLine(Buffer.concat(pending));
    pending = [];
    start = nl + 1;
  }
  if (start < chunk.length) pending.push(chunk.subarray(start));
});
sock.on('close', () => { log('INFO shim connection closed'); process.exit(1); });
