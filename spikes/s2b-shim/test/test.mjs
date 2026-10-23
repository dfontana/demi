#!/usr/bin/env node
// S2b scenario: S2's test.mjs adapted to the Rust shim, plus the requirements S2 only listed.
// Usage: SHIM_BIN=../target/release/demi-shim node test.mjs. Fresh /tmp dir; no network; no real state.
import { spawn, spawnSync, execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { bigData, SEP_TEXT } from './fixture.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const BIN = path.resolve(process.env.SHIM_BIN ?? path.join(here, '..', 'target', 'release', 'demi-shim'));
const tmp = fs.mkdtempSync(path.join('/tmp', 's2b-'));
const RT = path.join(tmp, 'rt');
process.env.SHIM_BIN = BIN; process.env.DEMI_RUNTIME_DIR = RT;
const FAKE = [process.execPath, path.join(here, 'fake-harness.mjs')];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const alive = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const ps = (pid, fields) => execFileSync('ps', ['-o', fields, '-p', String(pid)], { encoding: 'utf8' }).trim().split('\n').at(-1)?.trim();
const hwm = (pid) => { try { return fs.readFileSync(`/proc/${pid}/status`, 'utf8').match(/VmHWM:\s+(\d+)/)[1]; } catch { return '?'; } };
let failures = 0;
const check = (ok, msg) => { console.log(`${ok ? 'PASS' : 'FAIL'} ${msg}`); if (!ok) failures++; };
async function waitFor(fn, ms = 10000, step = 50) {
  const end = Date.now() + ms;
  while (Date.now() < end) { const v = await fn(); if (v) return v; await sleep(step); }
  return null;
}
const pidOf = (dir, which) => [...fs.readFileSync(path.join(dir, 'shim.log'), 'utf8').matchAll(new RegExp(`${which} pid=(\\d+)`, 'g'))].map((m) => Number(m[1])).at(-1);
const logLines = (dir, n = 1) => fs.readFileSync(path.join(dir, `events.${n}.log`)).toString('utf8').split('\n').slice(0, -1);
const sockOf = (id) => path.join(RT, 's', `${id}.sock`);
const startShim = (id, dir, extra = [], argv = FAKE, env = process.env) =>
  spawnSync(BIN, ['--dir', dir, '--id', id, '--launch', '1', ...extra, '--', ...argv], { encoding: 'utf8', env });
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
function client(sockPath) {
  return new Promise((res, rej) => {
    const s = net.connect(sockPath);
    const c = { s, lines: [], buf: '', closed: false };
    s.on('data', (d) => { c.buf += d; let i; while ((i = c.buf.indexOf('\n')) >= 0) { c.lines.push(c.buf.slice(0, i)); c.buf = c.buf.slice(i + 1); } });
    s.on('close', () => { c.closed = true; });
    s.once('connect', () => res(c));
    s.once('error', rej);
  });
}
const send = (c, o) => c.s.write(JSON.stringify(o) + '\n');
const find = (c, sub) => waitFor(() => c.lines.find((l) => l.includes(sub)), 5000);
async function shutdownViaClient(sockPath, close = true) {
  const c = await client(sockPath);
  send(c, { op: 'read', from: 1 << 30 });
  if (close) send(c, { op: 'close_stdin' });
  const exit = await find(c, '"event":"exit"');
  send(c, { op: 'ack_exit' });
  await find(c, '"op":"ack_exit"');
  c.s.destroy();
  return exit && JSON.parse(exit);
}

console.log(`tmp=${tmp} node=${process.version} platform=${os.platform()} shim=${BIN}`);
const A = path.join(tmp, 'agents', 'a1');

// 1. start daemon, prompt, kill -9 mid-stream
const d1 = runDaemon();
await waitFor(() => evs(d1.out).filter((e) => e.type === 'message_update').length >= 10, 10000);
const shimPid = pidOf(A, 'shim'), childPid = pidOf(A, 'child');
const shimRssStreaming = ps(shimPid, 'rss='), shimHwm = hwm(shimPid);
d1.kill('SIGKILL');
await d1.done;
const run1 = evs(d1.out);
console.log(`run1: daemon killed -9 after seq ${run1.at(-1).seq} (shim=${shimPid} child=${childPid})`);
check(alive(shimPid) && alive(childPid), 'shim and child alive after daemon kill -9');
const n0 = logLines(A).length; await sleep(1000); const n1 = logLines(A).length;
check(n1 > n0, `events.1.log still growing with no client (${n0} -> ${n1} records in 1s)`);
const S = JSON.parse(fs.readFileSync(path.join(tmp, 'daemon-state-a1.json'), 'utf8')).lastSeq;
check(run1.at(-1).seq - S <= 1 && run1.at(-1).seq >= S, `persisted lastSeq=${S}, run1 last printed=${run1.at(-1).seq} (<=1 at-least-once window)`);

// 2. restart daemon: resume, settle, get_state, close_stdin, exit
await sleep(1500);
const d2 = runDaemon();
const r2 = await Promise.race([d2.done, sleep(20000).then(() => 'timeout')]);
check(r2 !== 'timeout' && r2.code === 0, `restarted daemon finished cleanly (${JSON.stringify(r2)})`);
const run2 = evs(d2.out);
check(run2[0]?.seq === S + 1, `run2 resumed at seq ${run2[0]?.seq} == persisted+1 (${S + 1})`);
check(run2.every((e, i) => e.seq === S + 1 + i), `run2 contiguous ${run2[0]?.seq}..${run2.at(-1)?.seq}, no gaps/dupes`);
check(!d2.out.includes('GAP-OR-DUP'), 'daemon saw no gap/dup');
check(run2.some((e) => e.type === 'agent_settled'), 'run2 saw agent_settled');
const gs = d2.out.split('\n').find((l) => l.startsWith('GETSTATE '));
check(gs && JSON.parse(gs.slice(9)).id === 'gs-1', `get_state correlated response: ${gs?.slice(9, 90)}...`);
const exitLine = d2.out.split('\n').find((l) => l.startsWith('EXIT '));
check(!!exitLine, `daemon got exit notification: ${exitLine}`);
const exitJson = JSON.parse(fs.readFileSync(path.join(A, 'exit.1.json'), 'utf8'));
check(exitJson.code === 0 && exitJson.signal === null, `exit.1.json code=${exitJson.code} signal=${exitJson.signal} (close_stdin -> orderly exit)`);
check(!alive(childPid), 'child exited');
check(await waitFor(() => !alive(shimPid), 3000), 'shim exited after ack_exit');
check(!fs.existsSync(path.join(A, 'shim.sock')) && !fs.existsSync(sockOf('a1')), 'shim.sock and short socket removed');

// 3. log integrity + framing
const lines = logLines(A);
check(lines.every((l, i) => l.startsWith(`${i + 1}\t`)), `events.1.log seqs contiguous 1..${lines.length}`);
check(lines.length === exitJson.lastSeq, `exit.1.json lastSeq=${exitJson.lastSeq} == log records`);
const raw = fs.readFileSync(path.join(A, 'events.1.log'));
const bigIdx = lines.findIndex((l) => l.includes('"type":"big_blob"'));
const bigLine = lines[bigIdx].slice(lines[bigIdx].indexOf('\t') + 1);
const big = JSON.parse(bigLine);
const bigSha = createHash('sha256').update(bigLine).digest('hex');
const seen = [...run1, ...run2].find((e) => e.seq === bigIdx + 1);
check(big.data === bigData() && seen?.sha === bigSha, `2 MiB record intact in log (${Buffer.byteLength(bigLine)} bytes) and byte-identical at daemon (sha ${bigSha.slice(0, 12)})`);
const sepIdx = lines.findIndex((l) => l.includes(' '));
const sepRaw = lines[sepIdx].slice(lines[sepIdx].indexOf('\t') + 1);
const seenSep = [...run1, ...run2].find((e) => e.seq === sepIdx + 1);
check(JSON.parse(sepRaw).assistantMessageEvent.delta === SEP_TEXT && raw.includes(Buffer.from([0xe2, 0x80, 0xa8]))
  && seenSep?.sha === createHash('sha256').update(sepRaw).digest('hex'), 'U+2028/U+2029 record: one record, raw E2 80 A8 in log, byte-identical at daemon');
check(/client disconnected/.test(fs.readFileSync(path.join(A, 'shim.log'), 'utf8')), 'shim logged client disconnect after kill -9');

// 4. detachment: launcher's process group gets SIGHUP+SIGKILL, shim survives
const B = path.join(tmp, 'agents', 'b');
const launcher = spawn('sh', ['-c', `"${process.execPath}" "${path.join(here, 'daemon.mjs')}" "${tmp}" --agent b --spawn-only; sleep 30`], { detached: true, stdio: 'ignore' });
await waitFor(() => fs.existsSync(sockOf('b')), 5000);
await sleep(300);
const shimB = pidOf(B, 'shim'), childB = pidOf(B, 'child');
process.kill(-launcher.pid, 'SIGHUP'); process.kill(-launcher.pid, 'SIGKILL');
await sleep(500);
check(!alive(launcher.pid), `launcher (pgid ${launcher.pid}) killed with SIGHUP+SIGKILL to its group`);
const after = ps(shimB, 'ppid=,pgid=,sid=').split(/\s+/).map(Number);
const childIds = ps(childB, 'pgid=,sid=').split(/\s+/).map(Number);
check(alive(shimB) && alive(childB) && after[1] === shimB && after[2] === shimB,
  `shim b survived; ppid,pgid,sid=[${after}] (setsid); child pgid,sid=[${childIds}] (own group)`);
check(childIds[0] === childB && childIds[1] === shimB, 'child is leader of its own process group inside the shim session');
const dupe = startShim('b', B);
check(dupe.status === 1 && /shim.lock held/.test(dupe.stdout), `second shim for b refused by flock: ${dupe.stdout.trim()}`);
const rtMode = (fs.statSync(RT).mode & 0o777).toString(8), sMode = (fs.statSync(sockOf('b')).mode & 0o777).toString(8);
const relMode = (fs.statSync(path.join(B, 'shim.sock')).mode & 0o777).toString(8);
check(rtMode === '700' && sMode === '600' && relMode === '600', `runtime dir ${rtMode}, short socket ${sMode}, agentDir shim.sock ${relMode}`);
// single client with eviction
const c1 = await client(sockOf('b')); send(c1, { op: 'read', from: 1 }); await find(c1, '"op":"read"');
const c2 = await client(path.join(B, 'shim.sock')); send(c2, { op: 'status' });
const st = await find(c2, '"op":"status"');
check(await waitFor(() => c1.closed, 2000) && !!st, `new client evicted old one; status: ${st}`);
send(c2, { op: 'write', line: 'a\nb' });
check(!!(await find(c2, 'without LF')), 'write with embedded LF rejected');
c2.s.destroy();
await sleep(2000);
const rssIdle = ps(shimB, 'rss='), rssChild = ps(childB, 'rss=');
const exB = await shutdownViaClient(sockOf('b'));
check(exB?.code === 0, `agent b orderly shutdown via close_stdin (exit ${JSON.stringify(exB)})`);
check(await waitFor(() => !alive(shimB) && !alive(childB), 3000), 'shim b and child b gone');

// 5. signal{group:true} reaches grandchildren (Pi bash tool)
const G = path.join(tmp, 'agents', 'g');
check(startShim('g', G).status === 0, 'shim g started');
const cg = await client(sockOf('g'));
send(cg, { op: 'read', from: 1 });
send(cg, { op: 'write', line: JSON.stringify({ type: 'spawn_grandchild', id: 'sg' }) });
const gl = await find(cg, '"spawn_grandchild"');
const gpid = JSON.parse(gl.slice(gl.indexOf('\t') + 1)).data.pid, childG = pidOf(G, 'child');
check(alive(gpid) && ps(gpid, 'pgid=') === String(childG), `grandchild ${gpid} in child's group ${childG}`);
send(cg, { op: 'signal', sig: 'SIGTERM', group: true });
const exG = await find(cg, '"event":"exit"');
check(await waitFor(() => !alive(gpid) && !alive(childG), 3000) && JSON.parse(exG).signal === 'SIGTERM', `group SIGTERM killed child+grandchild; ${exG}`);
send(cg, { op: 'ack_exit' }); await find(cg, '"op":"ack_exit"'); cg.s.destroy();

// 6. shim kill -9 -> child gets EOF; no exit file; relaunch same launch: lock free, torn tail dropped, seq continues
const K = path.join(tmp, 'agents', 'k');
check(startShim('k', K).status === 0, 'shim k started');
const shimK = pidOf(K, 'shim'), childK = pidOf(K, 'child');
const ck = await client(sockOf('k')); send(ck, { op: 'read', from: 1 });
send(ck, { op: 'write', line: JSON.stringify({ type: 'get_state', id: 'k1' }) });
await find(ck, '"k1"'); ck.s.destroy();
process.kill(shimK, 'SIGKILL');
check(await waitFor(() => !alive(childK), 3000), 'shim killed -9 -> child saw stdin EOF and exited');
check(!fs.existsSync(path.join(K, 'exit.1.json')) && fs.existsSync(sockOf('k')), 'no exit.1.json; stale short socket left (=> interrupted)');
const kRecs = logLines(K).length;
fs.appendFileSync(path.join(K, 'events.1.log'), `${kRecs + 1}\t{"torn":`);
check(startShim('k', K).status === 0, 'relaunch on same agent dir: flock free, stale socket replaced');
const ck2 = await client(sockOf('k')); send(ck2, { op: 'read', from: 1 });
send(ck2, { op: 'write', line: JSON.stringify({ type: 'get_state', id: 'k2' }) });
await find(ck2, '"k2"'); ck2.s.destroy();
const kl = logLines(K);
check(kl.length === kRecs + 1 && kl.every((l, i) => l.startsWith(`${i + 1}\t`)) && !kl.some((l) => l.includes('torn')), `torn tail truncated; seq continued 1..${kl.length}`);

// 7. linger timeout: exit never acked -> shim leaves on its own and removes sockets
await shutdownViaClient(sockOf('k')); // tidy k
const T = path.join(tmp, 'agents', 't');
check(startShim('t', T, ['--linger-secs', '1']).status === 0, 'shim t started (linger 1s)');
const shimT = pidOf(T, 'shim');
const ct = await client(sockOf('t')); send(ct, { op: 'close_stdin' }); await find(ct, 'close_stdin'); ct.s.destroy();
check(await waitFor(() => !alive(shimT), 4000) && !fs.existsSync(sockOf('t')), 'unacked exit: shim exited after linger timeout, sockets removed');

// 8. sun_path: long agent dir is fine (relative bind + short path); long runtime dir fails closed
const longDir = path.join(tmp, 'x'.repeat(60), 'y'.repeat(50), 'agents', 'long');
check(startShim('long', longDir).status === 0 && (await shutdownViaClient(sockOf('long')))?.code === 0, `agent dir of ${Buffer.byteLength(longDir)} bytes works via short socket`);
const longRt = startShim('lr', path.join(tmp, 'agents', 'lr'), [], FAKE, { ...process.env, DEMI_RUNTIME_DIR: path.join(tmp, 'z'.repeat(100)) });
check(longRt.status === 1 && /> 103 bytes/.test(longRt.stdout), `long runtime dir refused: ${longRt.stdout.trim()}`);
fs.mkdirSync(path.join(tmp, 'open'), { mode: 0o755 });
const openRt = startShim('or', path.join(tmp, 'agents', 'or'), [], FAKE, { ...process.env, DEMI_RUNTIME_DIR: path.join(tmp, 'open') });
check(openRt.status === 1 && /0700/.test(openRt.stdout), `group/world-accessible runtime dir refused: ${openRt.stdout.trim()}`);

console.log(`RSS shim idle=${rssIdle} KiB, shim a after 2 MiB record (streaming)=${shimRssStreaming} KiB (peak VmHWM ${shimHwm} KiB), fake harness=${rssChild} KiB`);
await sleep(300);
const stray = execFileSync('ps', ['-eo', 'pid,args'], { encoding: 'utf8' }).split('\n').filter((l) => l.includes(tmp) || l.includes('fake-harness.mjs') || l.includes('sleep 300'));
check(stray.length === 0, `no stray processes (${stray.length})`);
console.log(failures ? `RESULT: ${failures} FAILED` : 'RESULT: ALL PASSED');
if (!failures) fs.rmSync(tmp, { recursive: true, force: true }); // keep evidence on failure
process.exit(failures ? 1 : 0);
