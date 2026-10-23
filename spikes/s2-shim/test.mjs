#!/usr/bin/env node
// Automated S2 scenario. Uses a fresh /tmp dir; never touches real Demi/Pi state. No network.
import { spawn, execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { bigData, SEP_TEXT } from './fixture.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const tmp = fs.mkdtempSync(path.join('/tmp', 's2-'));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const ps = (pid, fields) => execFileSync('ps', ['-o', fields, '-p', String(pid)], { encoding: 'utf8' }).trim().split('\n').at(-1)?.trim();
let failures = 0;
const check = (ok, msg) => { console.log(`${ok ? 'PASS' : 'FAIL'} ${msg}`); if (!ok) failures++; };
async function waitFor(fn, ms = 10000, step = 50) {
  const end = Date.now() + ms;
  while (Date.now() < end) { const v = fn(); if (v) return v; await sleep(step); }
  return null;
}
const pidOf = (dir, which) => {
  const log = fs.readFileSync(path.join(dir, 'shim.log'), 'utf8');
  return Number(log.match(new RegExp(`${which} pid=(\\d+)`))[1]);
};
const logLines = (dir) => fs.readFileSync(path.join(dir, 'events.log')).toString('utf8').split('\n').slice(0, -1);
function runDaemon(extra = []) {
  const p = spawn(process.execPath, [path.join(here, 'daemon.mjs'), tmp, ...extra], { stdio: ['ignore', 'pipe', 'inherit'] });
  p.out = '';
  p.stdout.on('data', (d) => { p.out += d; });
  p.done = new Promise((r) => p.on('exit', (code, sig) => r({ code, sig })));
  return p;
}
const evs = (out) => out.split('\n').filter((l) => l.startsWith('EV ')).map((l) => {
  const [, seq, type, len, sha] = l.split(' ');
  return { seq: Number(seq), type, len: Number(len), sha };
});
// Tiny client for direct shim conversations.
function client(sockPath) {
  return new Promise((res, rej) => {
    const s = net.connect(sockPath);
    const c = { s, lines: [], buf: '' };
    s.on('data', (d) => { c.buf += d; let i; while ((i = c.buf.indexOf('\n')) >= 0) { c.lines.push(c.buf.slice(0, i)); c.buf = c.buf.slice(i + 1); } });
    s.once('connect', () => res(c));
    s.once('error', rej);
  });
}
const send = (c, o) => c.s.write(JSON.stringify(o) + '\n');
async function shutdownViaClient(sockPath) {
  const c = await client(sockPath);
  send(c, { op: 'read', from: 1 << 30 });
  send(c, { op: 'close_stdin' });
  const exit = await waitFor(() => c.lines.find((l) => l.includes('"event":"exit"')), 5000);
  send(c, { op: 'ack_exit' });
  await waitFor(() => c.lines.find((l) => l.includes('"op":"ack_exit"')), 3000);
  c.s.destroy();
  return exit && JSON.parse(exit);
}

console.log(`tmp=${tmp} node=${process.version} platform=${os.platform()}`);
const A = path.join(tmp, 'agents', 'a1');

// 1. start daemon, prompt, kill -9 mid-stream
const d1 = runDaemon();
await waitFor(() => evs(d1.out).filter((e) => e.type === 'message_update').length >= 10, 10000);
const shimPid = pidOf(A, 'shim'), childPid = pidOf(A, 'child');
const shimRssStreaming = ps(shimPid, 'rss=');
d1.kill('SIGKILL');
await d1.done;
const run1 = evs(d1.out);
console.log(`run1: daemon killed -9 after seq ${run1.at(-1).seq} (shim=${shimPid} child=${childPid})`);
check(alive(shimPid) && alive(childPid), 'shim and child alive after daemon kill -9');
const n0 = logLines(A).length; await sleep(1000); const n1 = logLines(A).length;
check(n1 > n0, `events.log still growing with no client (${n0} -> ${n1} records in 1s)`);
const S = JSON.parse(fs.readFileSync(path.join(tmp, 'daemon-state-a1.json'), 'utf8')).lastSeq;
check(run1.at(-1).seq - S <= 1 && run1.at(-1).seq >= S, `persisted lastSeq=${S}, run1 last printed=${run1.at(-1).seq} (<=1 at-least-once window)`);

// 2. restart daemon: resume, settle, get_state, close_stdin, exit
await sleep(1500); // let more events accumulate while no daemon is connected
const d2 = runDaemon();
const r2 = await Promise.race([d2.done, sleep(20000).then(() => 'timeout')]);
check(r2 !== 'timeout' && r2.code === 0, `restarted daemon finished cleanly (${JSON.stringify(r2)})`);
const run2 = evs(d2.out);
check(run2[0]?.seq === S + 1, `run2 resumed at seq ${run2[0]?.seq} == persisted+1 (${S + 1})`);
check(run2.every((e, i) => e.seq === S + 1 + i), `run2 contiguous ${run2[0]?.seq}..${run2.at(-1)?.seq}, no gaps/dupes`);
check(!d2.out.includes('GAP-OR-DUP'), 'daemon saw no gap/dup');
check(run2.some((e) => e.type === 'agent_settled'), 'run2 saw agent_settled');
const gs = d2.out.split('\n').find((l) => l.startsWith('GETSTATE '));
check(gs && JSON.parse(gs.slice(9)).id === 'gs-1', `get_state correlated response: ${gs?.slice(9, 120)}...`);
const exitLine = d2.out.split('\n').find((l) => l.startsWith('EXIT '));
check(!!exitLine, `daemon got exit notification: ${exitLine}`);
const exitJson = JSON.parse(fs.readFileSync(path.join(A, 'exit.json'), 'utf8'));
check(exitJson.code === 0 && exitJson.signal === null, `exit.json code=${exitJson.code} signal=${exitJson.signal}`);
check(!alive(childPid), 'child exited');
check(await waitFor(() => !alive(shimPid), 3000), 'shim exited after ack_exit');
check(!fs.existsSync(path.join(A, 'shim.sock')), 'shim.sock removed');

// 3. log integrity + framing
const lines = logLines(A);
check(lines.every((l, i) => l.startsWith(`${i + 1}\t`)), `events.log seqs contiguous 1..${lines.length}`);
check(lines.length === exitJson.lastSeq, `exit.json lastSeq=${exitJson.lastSeq} == log records`);
const raw = fs.readFileSync(path.join(A, 'events.log'));
const bigIdx = lines.findIndex((l) => l.includes('"type":"big_blob"'));
const bigLine = lines[bigIdx].slice(lines[bigIdx].indexOf('\t') + 1);
const big = JSON.parse(bigLine);
check(big.data === bigData() && big.data.length === 2 * 1024 * 1024, `2 MiB record intact in log (line ${Buffer.byteLength(bigLine)} bytes)`);
const bigSha = createHash('sha256').update(bigLine).digest('hex');
const seen = [...run1, ...run2].find((e) => e.seq === bigIdx + 1);
check(seen && seen.sha === bigSha, `2 MiB record byte-identical at daemon (sha ${bigSha.slice(0, 12)})`);
const sepIdx = lines.findIndex((l) => l.includes(' '));
const sepEv = JSON.parse(lines[sepIdx].slice(lines[sepIdx].indexOf('\t') + 1));
check(sepEv.assistantMessageEvent.delta === SEP_TEXT, 'U+2028/U+2029 record parsed intact (one record, not split)');
check(raw.includes(Buffer.from([0xe2, 0x80, 0xa8])), 'raw U+2028 bytes present in log (LF-only framing)');
const seenSep = [...run1, ...run2].find((e) => e.seq === sepIdx + 1);
check(seenSep && seenSep.sha === createHash('sha256').update(lines[sepIdx].slice(lines[sepIdx].indexOf('\t') + 1)).digest('hex'), 'U+2028 record byte-identical at daemon');
check(/client disconnected/.test(fs.readFileSync(path.join(A, 'shim.log'), 'utf8')), 'shim logged clean client disconnect after kill -9');

// 4. detachment: launcher process (and its whole process group) dies, shim survives
const B = path.join(tmp, 'agents', 'b');
const launcher = spawn('sh', ['-c', `"${process.execPath}" "${path.join(here, 'daemon.mjs')}" "${tmp}" --agent b --spawn-only; sleep 30`], { detached: true, stdio: 'ignore' });
await waitFor(() => fs.existsSync(path.join(B, 'shim.sock')), 5000);
await sleep(300);
const shimB = pidOf(B, 'shim'), childB = pidOf(B, 'child');
const before = ps(shimB, 'ppid=,pgid=,sid=');
process.kill(-launcher.pid, 'SIGHUP'); process.kill(-launcher.pid, 'SIGKILL');
await sleep(500);
check(!alive(launcher.pid), `launcher (pgid ${launcher.pid}) killed with SIGHUP+SIGKILL to its group`);
check(alive(shimB) && alive(childB), `shim b survived; before ps ppid,pgid,sid=[${before}] launcher sid=${launcher.pid}`);
const after = ps(shimB, 'ppid=,pgid=,sid=').split(/\s+/).map(Number);
check(after[1] === shimB && after[2] === shimB, `shim is its own session leader (setsid): pgid=${after[1]} sid=${after[2]} reparented ppid=${after[0]}`);
await sleep(2000);
const rssIdle = ps(shimB, 'rss=');
const rssChild = ps(childB, 'rss=');
console.log(`RSS idle shim=${rssIdle} KiB, idle fake-harness=${rssChild} KiB, shim a while streaming (after 2 MiB record)=${shimRssStreaming} KiB`);
const exB = await shutdownViaClient(path.join(B, 'shim.sock'));
check(exB?.code === 0, `agent b orderly shutdown via close_stdin (exit ${JSON.stringify(exB)})`);
check(await waitFor(() => !alive(shimB) && !alive(childB), 3000), 'shim b and child b gone');

// 5. sun_path length: long agent dir, shim binds relative name; clients need a short path
const longDir = path.join(tmp, 'x'.repeat(60), 'y'.repeat(50), 'agents', 'long');
const longSock = path.join(longDir, 'shim.sock');
const shimL = spawn(process.execPath, [path.join(here, 'shim.mjs'), longDir, '--', process.execPath, path.join(here, 'fake-harness.mjs')], { detached: true, stdio: 'ignore' });
shimL.unref();
await waitFor(() => fs.existsSync(longSock), 5000);
let longErr = 'connected';
try { (await client(longSock)).s.destroy(); } catch (e) { longErr = e.code ?? e.message; }
console.log(`INFO absolute socket path ${Buffer.byteLength(longSock)} bytes: ${longErr}`);
const link = path.join(tmp, 'L');
fs.symlinkSync(longDir, link);
const exL = await shutdownViaClient(path.join(link, 'shim.sock'));
check(exL?.code === 0, `long-dir shim (bound relatively) reachable via short dir symlink ${path.join(link, 'shim.sock')}`);
check(await waitFor(() => !alive(shimL.pid), 3000), 'long-dir shim gone');

// 6. stray processes
await sleep(300);
const stray = execFileSync('ps', ['-eo', 'pid,args'], { encoding: 'utf8' }).split('\n').filter((l) => l.includes(tmp) || l.includes('fake-harness.mjs'));
check(stray.length === 0, `no stray processes (${stray.length})`);
console.log(failures ? `RESULT: ${failures} FAILED` : 'RESULT: ALL PASSED');
process.exit(failures ? 1 : 0);
