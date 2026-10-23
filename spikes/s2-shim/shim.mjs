#!/usr/bin/env node
// demi-shim spike: protocol-ignorant per-agent process holder.
// Usage: node shim.mjs <agentDir> -- <argv...>
// Files in agentDir: events.log ("<seq>\t<line>\n"), stderr.log, shim.log, shim.pid, shim.sock, exit.json.
// Socket protocol (LF-delimited, one JSON request per line, client -> shim):
//   {"op":"read","from":N}  stream records with seq >= N, then follow live
//   {"op":"write","line":S} write S + LF to child stdin (S must not contain LF)
//   {"op":"signal","sig":"SIGTERM"} | {"op":"status"} | {"op":"close_stdin"} | {"op":"ack_exit"}
// Shim -> client: raw log records "<seq>\t<line>\n" (first byte is a digit) interleaved
// with JSON replies/notifications (first byte '{'): {"ok":..}, {"event":"exit",...}.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';

const sep = process.argv.indexOf('--');
const agentDir = path.resolve(process.argv[2] ?? '');
const argv = sep > 0 ? process.argv.slice(sep + 1) : [];
if (!process.argv[2] || argv.length === 0) {
  process.stderr.write('usage: shim.mjs <agentDir> -- <argv...>\n');
  process.exit(2);
}
fs.mkdirSync(agentDir, { recursive: true });
const launchCwd = process.cwd();
// Bind the socket by a *relative* name from inside agentDir: sun_path is then just
// "shim.sock", so a long agentDir never hits the 104/108-byte sun_path limit on our side.
process.chdir(agentDir);
const logf = fs.openSync('shim.log', 'a');
const diag = (m) => fs.writeSync(logf, `${new Date().toISOString()} ${m}\n`);
process.on('SIGHUP', () => diag('ignored SIGHUP'));
process.on('SIGPIPE', () => {});

// --- event log + in-memory offset index (offsets[i] = byte offset of seq i+1) ---
const offsets = [];
let logSize = 0;
if (fs.existsSync('events.log')) { // relaunch in same dir: continue numbering
  const buf = fs.readFileSync('events.log');
  let p = 0, nl;
  while ((nl = buf.indexOf(0x0a, p)) !== -1) { offsets.push(p); p = nl + 1; }
  logSize = p;
  if (p !== buf.length) fs.truncateSync('events.log', p); // drop torn tail
}
const logW = fs.openSync('events.log', 'a');
const logR = fs.openSync('events.log', 'r');
let seq = offsets.length; // last assigned seq
const recEnd = (i) => (i + 1 < offsets.length ? offsets[i + 1] : logSize);

function append(lineBuf) {
  seq += 1;
  const rec = Buffer.concat([Buffer.from(`${seq}\t`), lineBuf, Buffer.from('\n')]);
  offsets.push(logSize);
  fs.writeSync(logW, rec);
  logSize += rec.length;
  for (const c of clients) pump(c);
}

// --- child ---
const errf = fs.openSync('stderr.log', 'a');
const child = spawn(argv[0], argv.slice(1), { cwd: launchCwd, stdio: ['pipe', 'pipe', errf] });
let exitInfo = null;
fs.writeFileSync('shim.pid', `${process.pid}\n`);
diag(`shim pid=${process.pid} child pid=${child.pid} argv=${JSON.stringify(argv)}`);
child.stdin.on('error', (e) => diag(`child stdin error: ${e.code}`)); // EPIPE after child exit

let pending = [];
child.stdout.on('data', (chunk) => { // always reading: no backpressure stall without clients
  let start = 0, nl;
  while ((nl = chunk.indexOf(0x0a, start)) !== -1) {
    pending.push(chunk.subarray(start, nl));
    append(pending.length === 1 ? pending[0] : Buffer.concat(pending));
    pending = [];
    start = nl + 1;
  }
  if (start < chunk.length) pending.push(chunk.subarray(start));
});
child.on('error', (e) => { diag(`spawn error ${e.message}`); finish(null, null, e.message); });
child.on('close', (code, signal) => finish(code, signal)); // after stdout fully drained

function finish(code, signal, error) {
  if (exitInfo) return;
  if (pending.length) { append(Buffer.concat(pending)); pending = []; } // unterminated tail line
  exitInfo = { code, signal, error, lastSeq: seq, at: new Date().toISOString() };
  fs.writeFileSync('exit.json.tmp', JSON.stringify(exitInfo) + '\n');
  fs.renameSync('exit.json.tmp', 'exit.json');
  diag(`child exited ${JSON.stringify(exitInfo)}; lingering until ack_exit`);
  for (const c of clients) pump(c);
}

// --- clients ---
const clients = new Set();

function send(c, data) {
  if (c.dead) return true;
  const ok = c.sock.write(data);
  if (!ok) c.blocked = true;
  return ok;
}

// Copy records [c.next, seq] from the log file to the client, honouring socket
// backpressure per client (the child is never throttled; the file is the buffer).
function pump(c) {
  if (c.dead || c.blocked || c.next === null) return;
  while (c.next <= seq) {
    const i = c.next - 1, len = recEnd(i) - offsets[i];
    const buf = Buffer.allocUnsafe(len);
    fs.readSync(logR, buf, 0, len, offsets[i]);
    c.next += 1;
    if (!send(c, buf)) return;
  }
  if (exitInfo && !c.exitSent) { c.exitSent = true; send(c, JSON.stringify({ event: 'exit', ...exitInfo }) + '\n'); }
}

function reply(c, obj) { send(c, JSON.stringify(obj) + '\n'); }

function handle(c, line) {
  let req;
  try { req = JSON.parse(line); } catch { return reply(c, { ok: false, error: 'bad json' }); }
  switch (req.op) {
    case 'read':
      c.next = Math.max(1, Number(req.from) || 1);
      c.exitSent = false;
      reply(c, { ok: true, op: 'read', from: c.next, seq });
      return pump(c);
    case 'write':
      if (typeof req.line !== 'string' || req.line.includes('\n')) return reply(c, { ok: false, op: 'write', error: 'line must be a string without LF' });
      if (exitInfo || child.stdin.writableEnded) return reply(c, { ok: false, op: 'write', error: 'stdin closed' });
      child.stdin.write(req.line + '\n');
      return reply(c, { ok: true, op: 'write' });
    case 'signal':
      try { child.kill(req.sig ?? 'SIGTERM'); return reply(c, { ok: true, op: 'signal' }); }
      catch (e) { return reply(c, { ok: false, op: 'signal', error: e.message }); }
    case 'status':
      return reply(c, { ok: true, op: 'status', shimPid: process.pid, childPid: child.pid, seq, exit: exitInfo, clients: clients.size });
    case 'close_stdin':
      child.stdin.end();
      return reply(c, { ok: true, op: 'close_stdin' });
    case 'ack_exit':
      if (!exitInfo) return reply(c, { ok: false, op: 'ack_exit', error: 'child still running' });
      reply(c, { ok: true, op: 'ack_exit' });
      diag('exit acknowledged; shutting down');
      try { fs.unlinkSync('shim.sock'); } catch {}
      c.sock.end(() => process.exit(0));
      setTimeout(() => process.exit(0), 1000).unref();
      return;
    default:
      return reply(c, { ok: false, error: `unknown op ${req.op}` });
  }
}

try { fs.unlinkSync('shim.sock'); } catch {} // stale socket from a dead shim
const server = net.createServer((sock) => {
  const c = { sock, next: null, blocked: false, dead: false, exitSent: false };
  clients.add(c);
  let buf = [];
  sock.on('data', (chunk) => {
    let start = 0, nl;
    while ((nl = chunk.indexOf(0x0a, start)) !== -1) {
      buf.push(chunk.subarray(start, nl));
      handle(c, Buffer.concat(buf).toString('utf8'));
      buf = [];
      start = nl + 1;
    }
    if (start < chunk.length) buf.push(chunk.subarray(start));
  });
  sock.on('drain', () => { c.blocked = false; pump(c); });
  const drop = () => { if (!c.dead) { c.dead = true; clients.delete(c); diag('client disconnected'); } };
  sock.on('error', (e) => { diag(`client error ${e.code}`); drop(); });
  sock.on('close', drop);
  diag('client connected');
});
server.listen('shim.sock', () => {
  fs.chmodSync('shim.sock', 0o600);
  diag('listening on shim.sock');
});
