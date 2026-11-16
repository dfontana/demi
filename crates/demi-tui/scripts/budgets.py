#!/usr/bin/env python3
"""Ticket 24 measurement: TUI first paint and sustained streaming (Linux, fake Pi only).

usage: budgets.py RELEASE_DEMI_IT_BINARY paint|stream [samples]
Prints one JSON line per sample. Uses a temporary HOME/XDG/runtime dir; kills everything it starts.
"""
import fcntl, json, os, pathlib, pty, re, select, signal, socket, struct, subprocess, sys, tempfile, termios, threading, time

BIN, MODE = sys.argv[1], sys.argv[2]
SAMPLES = int(sys.argv[3]) if len(sys.argv) > 3 else 5
ROWS, COLS = 36, 130
HZ = os.sysconf('SC_CLK_TCK')


class RPC:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX); self.s.settimeout(120); self.s.connect(str(path))
        self.r = self.s.makefile('rb'); self.n = 0
        self.call('hello', {'client': 'cli', 'protocolVersion': 5})

    def send(self, m, p):
        self.n += 1
        self.s.sendall((json.dumps({'jsonrpc': '2.0', 'id': self.n, 'method': m, 'params': p}) + '\n').encode())

    def call(self, m, p={}):
        self.send(m, p)
        while True:
            v = json.loads(self.r.readline())
            if v.get('id') == self.n:
                assert 'error' not in v, v
                return v['result']


def ticks(pid):
    f = pathlib.Path('/proc/%s/stat' % pid).read_text().rsplit(')', 1)[1].split()
    return (int(f[11]) + int(f[12])) / HZ


def children(pid):
    out = subprocess.run(['pgrep', '-P', str(pid)], capture_output=True, text=True).stdout.split()
    return [int(x) for x in out]


root = pathlib.Path(tempfile.mkdtemp(prefix='d24-', dir=os.environ.get('TMPDIR')))
work = root / 'work'; work.mkdir(); home = root / 'home'; home.mkdir()
(root / 'jj.toml').write_text('[snapshot]\nauto-update-stale = false\n')
env = {'PATH': os.environ['PATH'], 'HOME': str(home), 'XDG_STATE_HOME': str(home / 'state'),
       'XDG_DATA_HOME': str(home / 'data'), 'XDG_CONFIG_HOME': str(home / 'config'),
       'DEMI_RUNTIME_DIR': str(root / 'rt'), 'JJ_CONFIG': str(root / 'jj.toml'),
       'GIT_CONFIG_GLOBAL': '/dev/null', 'GIT_CONFIG_NOSYSTEM': '1',
       'DEMI_PI_COMMAND': json.dumps([BIN, 'fake-pi']), 'DEMI_SHIM_COMMAND': json.dumps([BIN, 'shim']),
       'TERM': 'xterm-256color', 'TMPDIR': str(root)}
sock = root / 'rt/demid.sock'
daemon = None


def start_daemon():
    global daemon
    log = open(root / 'daemon.log', 'ab')
    daemon = subprocess.Popen([BIN, 'daemon'], cwd=work, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
    wait_sock()


def wait_sock():
    for _ in range(1000):
        if sock.exists():
            try:
                RPC(sock).s.close(); return
            except Exception:
                pass
        time.sleep(.01)
    raise SystemExit('daemon socket never appeared')


def daemon_pid():
    out = subprocess.run(['pgrep', '-f', f'{BIN} daemon'], capture_output=True, text=True).stdout.split()
    for p in out:
        if str(root) in pathlib.Path('/proc/%s/environ' % p).read_bytes().decode('utf-8', 'replace'):
            return int(p)


def shutdown():
    try:
        RPC(sock).call('daemon.shutdown')
    except Exception:
        pass
    for _ in range(500):
        if not sock.exists():
            return
        time.sleep(.01)


def open_tui():
    t0 = time.monotonic()
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(work); os.execve(BIN, [BIN], env)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', ROWS, COLS, 0, 0))
    return pid, fd, t0


def close_tui(pid, fd):
    os.kill(pid, signal.SIGKILL); os.waitpid(pid, 0); os.close(fd)


def wait_for(fd, pattern, t0, timeout=60):
    buf = b''; first = None
    while time.monotonic() - t0 < timeout:
        if select.select([fd], [], [], .005)[0]:
            try:
                d = os.read(fd, 65536)
            except OSError:
                break
            now = time.monotonic()
            first = first or now
            buf += d
            if re.search(pattern, buf):
                return now - t0, first - t0
    raise SystemExit('timeout waiting for %r' % pattern)


def md_reply():
    return '\n'.join(['# Summary', '', 'Done with **bold** and `inline` text:', ''] +
                     ['- item %d with a [link](http://x/%d)' % (i, i) for i in range(12)] +
                     ['', '```rust', 'fn main() {', '    let v: Vec<u32> = (0..10).collect();', '    println!("{v:?}");', '}', '```', '', 'ENDMARK'])


def code_result(i):
    return '\n'.join('%d: fn f%d_%d() -> u32 { %d } // result line' % (j, i, j, j) for j in range(12))


def paint():
    start_daemon()
    c = RPC(sock)
    for label, ntools in [('small', 8), ('large', 998)]:
        turn = {'tools': [{'name': ['bash', 'read', 'edit', 'grep'][i % 4], 'args': {'command': 'echo %d' % i, 'path': 'src/f%d.rs' % i},
                           'result': code_result(i)} for i in range(ntools)], 'reply': md_reply()}
        script = root / ('script-%s.jsonl' % label); script.write_text(json.dumps(turn) + '\n')
        a = c.call('agents.spawn', {'role': 'worker', 'cwd': str(work), 'task': 'measured task', 'env': {'DEMI_FAKE_SCRIPT': str(script)}})['id']
        while c.call('agents.get', {'id': a})['row']['status'] != 'idle':
            time.sleep(.05)
        n = len(c.call('transcript.get', {'id': a, 'limit': 1000})['entries'])
        for mode in ['warm', 'cold']:
            for s in range(SAMPLES):
                if mode == 'cold':
                    shutdown()
                pid, fd, t0 = open_tui()
                full, first = wait_for(fd, rb'ENDMARK', t0)
                print(json.dumps({'transcript': label, 'entries': n, 'start': mode, 'firstByteMs': round(first * 1000), 'fullFrameMs': round(full * 1000)}), flush=True)
                close_tui(pid, fd)
                if mode == 'cold':
                    wait_sock(); c = RPC(sock)
                time.sleep(.5)
        c.call('agents.stop', {'id': a, 'mode': 'kill'})


def stream():
    start_daemon()
    chunks, delay = 5000, 5
    words = ''.join('w%04d%s' % (i, '\n' if i % 10 == 9 else ' ') for i in range(chunks))
    script = root / 'script-stream.jsonl'
    script.write_text(json.dumps({'reply': 'hi'}) + '\n' + json.dumps({'reply': words, 'chunks': chunks, 'delay_ms': delay}) + '\n')
    for s in range(SAMPLES):
        c = RPC(sock)
        a = c.call('agents.spawn', {'role': 'worker', 'cwd': str(work), 'task': 'warmup', 'env': {'DEMI_FAKE_SCRIPT': str(script)}})['id']
        while c.call('agents.get', {'id': a})['row']['status'] != 'idle':
            time.sleep(.05)
        cursor = c.call('transcript.get', {'id': a, 'limit': 10})['cursor']
        pid, fd, t0 = open_tui()
        wait_for(fd, rb'warmup|hi', t0)
        time.sleep(1)
        ev = {}
        sub = RPC(sock)
        sub.send('events.subscribe', {'ids': [a], 'since': {a: cursor}})
        stop = threading.Event()

        def reader():
            while not stop.is_set():
                try:
                    line = sub.r.readline()
                except Exception:
                    return
                if not line:
                    return
                now = time.monotonic(); v = json.loads(line)
                if v.get('method') == 'event':
                    d = v['params']['event']
                    if d.get('type') == 'update':
                        m = re.fullmatch(r'w(\d{4})[ \n]', str(d['data'].get('content', {}).get('text', '')))
                        if m: ev[int(m.group(1))] = now
        th = threading.Thread(target=reader, daemon=True); th.start()
        dpid = daemon_pid()
        pids = {'tui': pid, 'daemon': dpid}
        kids = children(dpid)
        for k in kids:
            pids['child%d' % k] = k
        seen = {}; best = -1; tail = b''
        c.call('agents.send', {'id': a, 'text': 'stream now'})
        base = {k: ticks(p) for k, p in pids.items()}
        t_start = time.monotonic(); sent_bytes = 0
        # CPU window: send to the last delta event; then 1.5 s more of screen capture
        cpu = None
        while time.monotonic() - t_start < 90:
            if cpu is None and chunks - 1 in ev:
                wall = time.monotonic() - t_start
                cpu = {k: round(100 * (ticks(p) - base[k]) / wall, 1) for k, p in pids.items()}; t_done = time.monotonic()
            if cpu is not None and time.monotonic() - t_done > 1.5:
                break
            if select.select([fd], [], [], .005)[0]:
                try:
                    d = os.read(fd, 65536)
                except OSError:
                    break
                now = time.monotonic(); sent_bytes += len(d)
                data = tail + d; tail = data[-8:]
                for m in re.finditer(rb'w(\d{4})', data):
                    n = int(m.group(1))
                    if n > best:
                        for k in range(best + 1, n + 1):
                            seen[k] = now
                        best = n
        stop.set()
        lat = sorted((seen[n] - ev[n]) * 1000 for n in seen if n in ev and seen[n] >= ev[n] - 0.05)
        pc = lambda q: round(lat[min(len(lat) - 1, int(q * len(lat)))]) if lat else None
        first_ev, last_ev = min(ev.values()), max(ev.values())
        print(json.dumps({'sample': s, 'wallS': round(wall, 1), 'deltas': len(ev), 'deltasPerS': round(len(ev) / (last_ev - first_ev), 1),
                          'cpuPercentOfOneCore': cpu, 'ptyBytes': sent_bytes, 'latencyMs': {'n': len(lat), 'p50': pc(.5), 'p95': pc(.95), 'max': round(lat[-1]) if lat else None, 'p50PerThousand': [round(sorted((seen[n] - ev[n]) * 1000 for n in range(b, b + 1000) if n in seen and n in ev)[400]) for b in range(0, chunks, 1000)], 'over500ms': sum(1 for x in lat if x > 500), 'maxAtDelta': max((n for n in seen if n in ev), key=lambda n: seen[n] - ev[n], default=None)}}), flush=True)
        close_tui(pid, fd); sub.s.close()
        c.call('agents.stop', {'id': a, 'mode': 'kill'})
        for _ in range(200):
            try:
                c.call('agents.remove', {'id': a}); break
            except AssertionError:
                time.sleep(.05)


try:
    {'paint': paint, 'stream': stream}[MODE]()
finally:
    shutdown()
    if daemon:
        try: daemon.wait(timeout=3)
        except Exception: daemon.kill()
    subprocess.run(['pkill', '-9', '-f', str(root)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
