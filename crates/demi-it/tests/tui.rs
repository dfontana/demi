//! PTY smoke test for the real `demi` TUI over demid and demi-fake.
//! Uses Python's standard-library pty module, so the test adds no PTY crate or
//! network requirement.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::Value;
mod common;
use common::{BIN, WAIT, World};

impl World {
    fn new() -> Self {
        let mut world = Self::sandbox();
        fs::write(world.path("jj.toml"), "[user]\nname = \"TUI test\"\nemail = \"tui@example.invalid\"\n\n[snapshot]\nauto-update-stale = false\n").unwrap();
        world.extra_env.extend([
            ("DEMI_FAKE_COMPACT_DELAY_MS".into(), "500".into()),
            ("TERM".into(), "xterm-256color".into()),
        ]);
        world
    }
}

/// A Python model of the PTY screen for the drivers below: ratatui writes
/// only changed cells, so a byte search can miss text that is on screen.
/// It models a 28x110 terminal unless told otherwise, and needs `codecs` and
/// `re` imported.
macro_rules! pty_screen {
    () => {
        r#"
# Ratatui writes only changed cells, so text checks need a screen model:
# cursor moves, clears and the alternate screen; styles are ignored.
CSI = re.compile(r'\x1b\[([0-?]*)([ -/]*)([@-~])')
class Screen:
    def __init__(s, rows=28, cols=110):
        s.rows, s.cols = rows, cols
        s.decoder, s.tail = codecs.getincrementaldecoder('utf-8')('replace'), ''
        s.clear()
    def clear(s):
        s.grid, s.r, s.c = [[' ']*s.cols for _ in range(s.rows)], 0, 0
    def feed(s, data):
        t, s.tail, i = s.tail + s.decoder.decode(bytes(data)), '', 0
        while i < len(t):
            ch = t[i]
            if ch == '\x1b':
                m = CSI.match(t, i)
                if t.startswith('\x1b_', i):
                    # APC (kitty graphics): not text.
                    end = t.find('\x1b\\', i)
                    if end < 0:
                        s.tail = t[i:]
                        break
                    i = end + 2
                    continue
                if m:
                    p, final = m.group(1), m.group(3)
                    if final == 'H' and not p.startswith('?'):
                        row, col = (p.split(';') + ['', ''])[:2]
                        s.r, s.c = int(row or 1)-1, int(col or 1)-1
                    elif (final == 'J' and p in ('2', '3')) or (p == '?1049' and final in 'hl'):
                        s.clear()
                    i = m.end()
                    continue
                if i+1 == len(t) or t[i+1] == '[':
                    s.tail = t[i:]
                    break
                i += 2
                continue
            if ch == '\r': s.c = 0
            elif ch == '\n': s.r = min(s.r+1, s.rows-1)
            elif ch >= ' ':
                if s.r < s.rows and s.c < s.cols: s.grid[s.r][s.c] = ch
                s.c += 1
            i += 1
    def text(s):
        return '\n'.join(''.join(row) for row in s.grid)
"#
    };
}

// These adversarial PTYs use only a disposable Unix socket, never a real
// daemon/harness. The peer deliberately accepts requests without replying.
const ADVERSARIAL_PTY: &str = concat!(
    r#"
import codecs, fcntl, json, os, pathlib, pty, re, select, shlex, signal, socket, struct, sys, termios, threading, time
binary, mode = os.environ['DEMI_BIN'], os.environ['PTY_CASE']
root = pathlib.Path(os.environ['DEMI_RUNTIME_DIR'])
root.mkdir(mode=0o700, parents=True, exist_ok=True)
listener = socket.socket(socket.AF_UNIX)
listener.bind(str(root / 'demid.sock'))
listener.listen()
listener.settimeout(.1)
done, release, interrupted = threading.Event(), threading.Event(), threading.Event()
sent, responses, interrupts, calls, connections = [], [], [], [], []
begins, ends, subscribers = [], [], []
controls, writes = [], []
interrupt_release = threading.Event()
control_releases = [threading.Event(), threading.Event()]
wire = threading.RLock()
seq = 0
entries = []
requests = []
def send(c, value):
    with wire:
        c.sendall((json.dumps({'jsonrpc':'2.0', **value})+'\n').encode())
        writes.append(value)
def push(method, params):
    for c in list(subscribers):
        try: send(c, {'method':method, 'params':params})
        except OSError: pass
def event(agent, value):
    global seq
    seq += 1
    push('event', {'agentId':agent, 'cursor':{'launch':1,'seq':seq,'idx':0}, 'at':seq, 'event':value})
def rows():
    ids = ['w1','w2','w3'] if mode == 'help-mouse' else ['w1','w2']
    return [{'id':id,'name':id,'role':'worker','depth':0,'harness':'pi','cwd':str(root),'lifecycle':{'state':'running'},'status':'idle','openRequests':0,'subagentsRunning':0} for id in ids]
def open_request(req):
    requests.append(req)
    event(req['agentId'], {'type':'interaction_open', 'data':req})
def close_request(req):
    requests[:] = [r for r in requests if r['id'] != req['id']]
    event(req['agentId'], {'type':'interaction_close', 'data':{'request_id':req['id'], 'outcome':'answered'}})
def text_request(id, agent):
    return {'id':id, 'agentId':agent, 'createdAt':1, 'nativeId':id, 'body':{'kind':'elicitation','request':{'mode':'form','sessionId':'s','message':'Compose reply '+id,'requestedSchema':{'type':'object','properties':{'answer':{'type':'string','default':'default-'+id}}}}}}
if mode == 'inbox': requests = [text_request('A','w1'), text_request('B','w2')]
if mode in ('cancel','inbox-help'): requests = [text_request('B','w2')]
PNG_1X1 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=='
if mode.startswith('graphics'):
    os.environ['TERM'] = 'xterm-kitty'
    entries = [
        {'at':1,'update':{'sessionUpdate':'user_message_chunk','messageId':'u1','content':{'type':'text','text':'look at this'}}},
        {'at':1,'update':{'sessionUpdate':'user_message_chunk','messageId':'u1','content':{'type':'image','data':PNG_1X1,'mimeType':'image/png'}}},
        {'at':2,'update':{'sessionUpdate':'agent_message_chunk','messageId':'m1','content':{'type':'text','text':'Diagram:\n\n```mermaid\nflowchart LR\n  A[Start] --> B[Done]\n```\n'}}},
    ]
def connection(c):
    try:
        for line in c.makefile('rb'):
            req = json.loads(line)
            m = req['method']
            calls.append(m)
            if mode == 'hung':
                done.wait(10)
                return
            if m == 'transcript.get' and mode == 'push' and len(subscribers) > 1:
                # Force replay to arrive before the new snapshot.
                time.sleep(.15)
            if m == 'events.subscribe':
                subscribers.append(c)
                if mode == 'push' and len(subscribers) > 1:
                    # Replay from the requested cursor, including a repeated
                    # boundary to prove client-side deduplication as well.
                    assert req['params']['since']['w1']['seq'] == 1, req
                    send(c, {'method':'event', 'params':{'agentId':'w1','cursor':{'launch':1,'seq':1,'idx':0},'at':1,'event':{'type':'update','data':entries[0]['update']}}})
                result = {}
            elif m == 'hello': result = {'daemonVersion':'fixture','protocolVersion':req['params']['protocolVersion']}
            elif m == 'director.ensure': result = {'id':'w1','name':'w1'}
            elif m == 'agents.list': result = rows()
            elif m == 'requests.list':
                result = list(requests)
                if mode == 'snapshot-race':
                    busy = rows()[1]
                    busy['status'] = 'thinking'
                    push('row', busy)
                    open_request(text_request('R','w2'))
                    time.sleep(.5) # let the TUI drain pushes before this snapshot completes
            elif m == 'transcript.get': result = {'entries':list(entries), 'cursor':{'launch':1,'seq':seq,'idx':0} if seq else None, 'before':None, 'unavailableLaunches':[]}
            elif m == 'agents.commands':
                result = [{'name':'name','source':'builtin','action':'name'}] if mode == 'spinner' else []
            elif m == 'agents.send':
                sent.append(req['params'])
                if mode in ('pending','spinner'): release.wait(10)
                result = 'sent'
            elif m == 'agents.control' and mode == 'spinner':
                controls.append(req['params'])
                index = len(controls)-1
                control_releases[index].wait(10)
                if index == 1:
                    send(c, {'id':req['id'],'error':{'code':-32000,'message':'spinner control refused'}})
                    continue
                result = {'kind':'session_name','data':{'name':'Spinner journey'}}
            elif m == 'agents.interrupt':
                interrupts.append(req['params'])
                interrupted.set()
                if mode == 'spinner':
                    interrupt_release.wait(10)
                    push('row', rows()[0])
                result = {'cleared':[]}
            elif m == 'attach.begin':
                # Like demid's default wait: the turn settles after an interrupt.
                begins.append(req['params'])
                (interrupted if mode == 'attach' else done).wait(10)
                result = {'leaseId':'L1','argv':['touch',str(root/'foreground-ran')],'cwd':str(root),'env':{},'unsetEnv':[],'zmxSession':'demi-w1-L1'}
            elif m == 'attach.end':
                ends.append(req['params'])
                result = {'leaseId':'L1','state':'attached','zmxSession':'demi-w1-L1','startedAt':1,'notice':'fake notice'}
            elif m == 'requests.respond':
                responses.append(req['params'])
                close_request(next(r for r in requests if r['id'] == req['params']['requestId']))
                result = {}
            else: result = {}
            send(c, {'id':req['id'],'result':result})
    except (OSError, ValueError): pass
def serve():
    while not done.is_set():
        try: c, _ = listener.accept()
        except socket.timeout: continue
        except OSError: break
        connections.append(c)
        threading.Thread(target=connection,args=(c,),daemon=True).start()
threading.Thread(target=serve,daemon=True).start()
if mode == 'backspace':
    editor = root/'editor-state.py'
    editor.write_text("import json, os, pathlib, termios\n"
        "attrs = termios.tcgetattr(0)\n"
        "pathlib.Path(os.environ['DEMI_RUNTIME_DIR'], 'editor-state.json').write_text(json.dumps({'canonical': bool(attrs[3] & termios.ICANON), 'echo': bool(attrs[3] & termios.ECHO)}))\n")
    os.environ['EDITOR'] = 'python3 '+shlex.quote(str(editor))
pid, fd = pty.fork()
if pid == 0: os.execve(binary,[binary],os.environ.copy())
fcntl.ioctl(fd,termios.TIOCSWINSZ,struct.pack('HHHH',28,110,1100 if mode.startswith('graphics') else 0,560 if mode.startswith('graphics') else 0))
"#,
    pty_screen!(),
    r#"screen = Screen()
def shown(text): return text in screen.text()
buf, status = bytearray(), None
def collect(duration=.15):
    end = time.monotonic()+duration
    while time.monotonic()<end:
        readable, _, _ = select.select([fd],[],[],.02)
        if readable:
            try: data = os.read(fd,65536)
            except OSError: break
            if not data: break
            buf.extend(data)
            screen.feed(data)
def wait_for(predicate, timeout=4):
    end = time.monotonic()+timeout
    while not predicate():
        collect(.03)
        assert time.monotonic()<end, ('condition timed out',mode,screen.text(),calls,sent,responses)
def key(data, delay=.05):
    os.write(fd,data)
    collect(delay)
# The TUI enables kitty keyboard flags, so Escape is the unambiguous CSI u
# form: a raw ESC followed by another key could parse as Alt+key.
ESC = b'\x1b[27u'
SPINNER_FRAMES = '⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏'
def paste(data): key(b'\x1b[200~'+data+b'\x1b[201~')
def quiet(period):
    before = len(buf)
    collect(period)
    return len(buf) == before
def quit_ui():
    key(ESC+ESC+b'q')
def wait_exit():
    global status
    end = time.monotonic()+2
    while time.monotonic()<end:
        got, st = os.waitpid(pid,os.WNOHANG)
        if got:
            status = st
            collect(.1)
            assert os.WIFEXITED(st) and os.WEXITSTATUS(st)==0, st
            attrs = termios.tcgetattr(fd)
            assert attrs[3] & termios.ICANON and attrs[3] & termios.ECHO
            assert b'\x1b[?2004l' in buf and b'\x1b[?1049l' in buf
            assert b'\x1b]2;\x1b\\' in buf, 'terminal title was not restored'
            assert b'\x1b[?1049l\x1b[2J' not in buf, 'normal screen was erased'
            return
        collect(.02)
    raise AssertionError(('q did not exit promptly', mode, screen.text(), calls))
try:
    wait_for(lambda: b'\x1b[?2004h' in buf)
    QUERY = b'\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c'
    if mode.startswith('graphics'):
        # A fake terminal: answers kitty's graphics query, DA1 only, or nothing.
        wait_for(lambda: QUERY in buf)
        if mode == 'graphics': os.write(fd, b'\x1b_Gi=31;OK\x1b\\\x1b[?62;22;52c')
        elif mode == 'graphics-da1': os.write(fd, b'\x1b[?62;22c')
        elif mode in ('graphics-split-late', 'graphics-abandoned-apc'): os.write(fd, b'\x1b_Gi=31;O')
        elif mode in ('graphics-split-da1', 'graphics-abandoned-da1'):
            os.write(fd, b'\x1b_Gi=31;OK\x1b\\\x1b[?62;')
    else:
        collect(.1)
        assert b'\x1b_G' not in buf, 'graphics query sent to a terminal that is not kitty'
    if mode == 'hung':
        wait_for(lambda: 'hello' in calls)
        key(b'q',.05)
        wait_exit()
    else:
        wait_for(lambda: shown('w1') and calls.count('transcript.get')>=1)
        if mode == 'kitty':
            wait_for(lambda: b'\x1b]2;demi (0)\x1b\\' in buf)
            open_request(text_request('K', 'w2'))
            wait_for(lambda: b'\x1b]2;demi (1)\x1b\\' in buf)
            close_request(next(request for request in requests if request['id'] == 'K'))
            wait_for(lambda: b'\x1b]2;demi (0)\x1b\\' in buf)
            quit_ui()
        elif mode == 'snapshot-race':
            wait_for(lambda: shown('thinking'))
            assert len(requests)==1 and requests[0]['id']=='R', (requests,screen.text())
            key(b'r')
            wait_for(lambda: shown('Compose reply R') and shown('default-R'))
            assert calls.count('agents.list') == 1 and calls.count('requests.list') == 1, calls
            quit_ui()
        elif mode == 'backspace':
            key(b'i')
            cases = [
                ('legacy DEL burst', [b'\x7f'*3], 'KEEP'),
                ('legacy BS burst', [b'\x08'*3], 'KEEP'),
                ('legacy BS paced', [b'\x08']*3, 'KEEP'),
                ('CSI-u Backspace', [b'\x1b[127u'*3], 'KEEP'),
                ('kitty Press/Repeat/Release', [b'\x1b[127;1:1u'+b'\x1b[127;1:2u'*2+b'\x1b[127;1:3u'], 'KEEP'),
                ('mixed legacy/protocol', [b'\x08\x7f\x1b[127;1:2u'], 'KEEP'),
                ('release only', [b'\x1b[127;1:3u'*3], 'KEEPxyz'),
            ]
            for phase in ('initial', 'resumed'):
                if phase == 'resumed':
                    key(b'\x07') # suspended $EDITOR records its terminal mode
                    wait_for(lambda: (root/'editor-state.json').exists() and buf.count(b'\x1b[>7u') == 2)
                    assert json.loads((root/'editor-state.json').read_text()) == {'canonical': True, 'echo': True}
                    assert buf.count(b'\x1b[<1u') == 1, 'keyboard flags not popped for editor'
                attrs = termios.tcgetattr(fd)
                assert not attrs[3] & (termios.ICANON | termios.ECHO), (phase, attrs)
                assert not attrs[0] & (termios.ICRNL | termios.IXON), (phase, attrs)
                for label, chunks, expected in cases:
                    n = len(sent)
                    paste(b'KEEPxyz')
                    wait_for(lambda: shown('KEEPxyz'))
                    for chunk in chunks: key(chunk, .02)
                    key(b'\r')
                    wait_for(lambda: len(sent) == n+1)
                    assert sent[-1]['text'] == expected, (phase, label, sent[-1])
                    wait_for(lambda: shown('Message accepted') and not shown('KEEP'))
            # The inbox editor uses the same terminal-event normalization.
            open_request(text_request('BS', 'w1'))
            key(ESC+ESC+b'r')
            wait_for(lambda: shown('default-BS'))
            key(b'\x08'*2+b'\x1b[127;1:2u\x1b[127;1:3u\r')
            wait_for(lambda: len(responses) == 1)
            assert responses[0]['response']['response']['content']['answer'] == 'default', responses
            wait_for(lambda: shown('Inbox response accepted'))
            quit_ui()
        elif mode == 'gw':
            key(b'ithe dog goes')
            wait_for(lambda: shown('the dog goes'))
            key(ESC+b'gw')
            # From freshly typed EOF: aa=goes, ab=dog, ac=the.
            wait_for(lambda: shown('ace abg aaes'))
            key(b'aa')
            wait_for(lambda: shown('the dog goes') and shown('NORMAL'))
            key(b'creplacement\r')
            wait_for(lambda: len(sent) == 1)
            assert sent[0]['text'] == 'the dog replacement', sent
            wait_for(lambda: shown('Message accepted'))
            quit_ui()
        elif mode == 'paste':
            key(b'iPRIVATE DRAFT'+ESC)
            paste(b'%diINJECTED\r\nq')
            wait_for(lambda: shown('PRIVATE DRAFT%diINJECTED'))
            assert sent == [], sent
            # No full redraw or terminal traffic at 35 ms idle cadence: the
            # output settles, then stays silent across several polls.
            wait_for(lambda: quiet(.3))
            assert quiet(1), 'idle frontend kept drawing'
            # Helix normalizes pasted line endings to the document's LF.
            key(b'\r')
            wait_for(lambda: len(sent)==1)
            assert sent[0]['text'] == 'PRIVATE DRAFT%diINJECTED\nq', sent
            quit_ui()
        elif mode == 'pending':
            key(b'ioriginal\r')
            wait_for(lambda: len(sent)==1)
            key(b' new draft\r')
            wait_for(lambda: shown('not sent again') and shown('original new draft'))
            assert len(sent)==1, sent
            release.set()
            wait_for(lambda: shown('Message accepted'))
            wait_for(lambda: shown('original new draft'))
            key(b'\r')
            wait_for(lambda: len(sent)==2)
            assert sent[0]['text']=='original' and sent[1]['text']=='original new draft', sent
            # The accepted send clears the draft and puts the input back in
            # Insert; an Esc sent before that completion would be undone.
            wait_for(lambda: not shown('original new draft'))
            quit_ui()
        elif mode == 'spinner':
            # Inspect the actual footer, not old bytes or the tree's activity
            # glyph. No daemon reply/push is allowed during these samples.
            def footer(): return ''.join(screen.grid[-1]).rstrip()
            def spinning(): return footer().startswith(tuple(SPINNER_FRAMES))
            def animates(message):
                wait_for(lambda: spinning() and message in footer())
                before_writes, frames = len(writes), set()
                end = time.monotonic()+.45
                while time.monotonic()<end:
                    collect(.03)
                    line = footer()
                    assert spinning() and message in line, (message,line)
                    frames.add(line[0])
                assert len(frames)>=2, ('spinner did not advance without daemon output',frames,footer())
                assert len(writes)==before_writes, ('daemon output during animation sample',writes[before_writes:])
            def stopped(message):
                wait_for(lambda: message in footer() and not spinning())
                collect(.15)
                assert not spinning() and message in footer(), footer()
                assert quiet(.35), ('idle footer kept redrawing',footer())
            wait_for(lambda: 'agents.commands' in calls)
            key(b'ioriginal\r')
            wait_for(lambda: len(sent)==1)
            animates('Action pending; draft retained until confirmed')
            key(b' edited while waiting')
            wait_for(lambda: shown('original edited while waiting'))
            assert len(sent)==1, sent
            # The send acknowledgement is not the end of a turn. Silence
            # after the pushed active row must still show progress.
            busy = rows()[0]
            busy['status'] = 'thinking'
            push('row', busy)
            wait_for(lambda: shown('thinking'))
            release.set()
            wait_for(lambda: 'Message accepted' in footer())
            animates('Message accepted')
            assert shown('original edited while waiting'), screen.text()
            # Ctrl+C is the existing interrupt action, not a local spinner
            # cancellation. It stops only after the daemon confirms idle.
            key(b'\x03')
            wait_for(lambda: len(interrupts)==1)
            assert interrupts[0]['id']=='w1', interrupts
            animates('Action pending; draft retained until confirmed')
            interrupt_release.set()
            stopped('Interrupt confirmed for w1')
            assert shown('original edited while waiting'), screen.text()
            other = rows()[1]
            other['status'] = 'thinking'
            push('row', other)
            wait_for(lambda: shown('thinking'))
            stopped('Interrupt confirmed for w1') # background activity is not focused work
            # A slow control has the same liveness feedback and preserves its
            # useful status text; success clears the pending indicator.
            key(ESC+b'%di/name Spinner journey\r')
            wait_for(lambda: len(controls)==1)
            assert controls[0]['action']=={'kind':'set_session_name','data':{'name':'Spinner journey'}}, controls
            animates("Updating w1's session name")
            control_releases[0].set()
            stopped("Updated w1's session name to Spinner journey")
            key(b'/name Rejected\r')
            wait_for(lambda: len(controls)==2)
            animates("Updating w1's session name")
            control_releases[1].set()
            stopped('spinner control refused')
            assert shown('/name Rejected'), screen.text()
            # Arming and cancelling a kill is not external work and must not
            # start an animation or accidentally dispatch a stop request.
            key(ESC+ESC+b' x')
            stopped('Kill w1?')
            key(b'n')
            stopped('Kill w1 cancelled')
            assert 'agents.stop' not in calls and len(sent)==1 and len(controls)==2, calls
            quit_ui()
        elif mode == 'inbox':
            key(b'r')
            wait_for(lambda: shown('Compose reply A'))
            paste(b' DRAFT FOR A')
            wait_for(lambda: shown('default-A DRAFT FOR A'))
            # A disappears by push; B must start with its own fresh draft.
            close_request(requests[0])
            wait_for(lambda: shown('Compose reply B') and not shown('Compose reply A'))
            assert shown('default-B') and not shown('DRAFT FOR A'), screen.text()
            mark = len(buf)
            key(b'\x07') # external $EDITOR=true
            # Re-entering the alternate screen shows a blank screen; the TUI must
            # repaint it from bytes written after that point.
            def repainted():
                after = bytes(buf[mark:])
                if b'\x1b[?1049h' not in after: return False
                redraw = Screen()
                redraw.feed(after.rsplit(b'\x1b[?1049h',1)[1])
                return 'Compose reply B' in redraw.text() and 'Inbox' in redraw.text()
            wait_for(repainted)
            key(b'\r')
            wait_for(lambda: len(responses)==1)
            assert responses[0]['requestId']=='B', responses
            assert responses[0]['response']['response']['content']['answer']=='default-B', responses
            wait_for(lambda: shown('Inbox response accepted'))
            quit_ui()
        elif mode == 'cancel':
            key(b'r[]x')
            wait_for(lambda: shown('default-B[]x'))
            key(b'\x03')
            wait_for(lambda: len(interrupts)==1)
            assert interrupts[0]['id']=='w2', interrupts
            assert responses==[], responses
            wait_for(lambda: shown('Interrupt confirmed for w2'))
            key(b'\x18')
            wait_for(lambda: len(responses)==1)
            assert responses[0]['requestId']=='B' and responses[0]['response']['response']['action']=='cancel', responses
            # The completion resets the inbox editor; quit only after it.
            wait_for(lambda: shown('Inbox response accepted'))
            quit_ui()
        elif mode == 'inbox-help':
            key(b'r')
            wait_for(lambda: shown('Compose reply B') and shown('default-B'))
            # Helix `gh r ?` puts `?` through the pending replace command.
            # It is not a global help keystroke until the editor ignores it.
            key(ESC+b'ghr?Z')
            wait_for(lambda: shown('?efault-B') and not shown('Keys'))
            assert sent==[] and responses==[], (sent,responses)
            quit_ui()
        elif mode == 'help-mouse':
            key(b'j')
            wait_for(lambda: shown('w2 Pi'))
            key(b'?')
            wait_for(lambda: shown('Keys'))
            key(b'\x1b[<0;20;4M')
            assert shown('Keys')
            key(b'\x03')
            wait_for(lambda: len(interrupts)==1)
            assert interrupts[0]['id']=='w2', interrupts
            quit_ui()
        elif mode == 'attach':
            key(b' a')
            wait_for(lambda: len(begins)==1 and shown("waiting for w1's turn to settle"))
            # attach.begin waits on its own connection; pushes continue.
            busy = rows()[1]
            busy['status'] = 'thinking'
            push('row', busy)
            wait_for(lambda: shown('thinking'))
            assert calls.count('agents.list') == 1, calls
            key(b'\x03')
            wait_for(lambda: len(interrupts)==1)
            assert interrupts[0]['id']=='w1', interrupts
            wait_for(lambda: (root/'foreground-ran').exists())
            wait_for(lambda: shown('lease retained for demi-w1-L1'))
            assert ends == [{'id':'w1','leaseId':'L1'}], ends
            quit_ui()
        elif mode == 'bell':
            assert shown('? help · q quit'), screen.text()
            open_request(text_request('A','w1'))
            collect(.3)
            assert buf.count(b'\x07')==0, 'focused agent should not ring in the visible TUI'
            open_request(text_request('B','w2'))
            wait_for(lambda: buf.count(b'\x07')==1)
            collect(.8)
            assert calls.count('requests.list') == 1, calls
            assert buf.count(b'\x07')==1, 'rang again for the same question'
            open_request(text_request('C','w2'))
            wait_for(lambda: buf.count(b'\x07')==2)
            key(b' ')
            wait_for(lambda: shown('Leader') and shown('ctrl+r resume all'))
            for row in ['a attach    r inbox', 's park      x kill', 'R resume   ctrl+r resume all', '? help']:
                assert shown(row), screen.text()
            key(b'?')
            wait_for(lambda: shown('Keys') and shown('needing input') and shown('Inbox'))
            for entry in ['pgup/pgdn  move 10 agents', 'Leader (space + key)',
                          'space a  attach', 'space r  inbox', 'space s  park',
                          'space x, then y  kill (confirm; parked: stop)',
                          'space R  resume', 'space ctrl+r  resume all', 'space ?  this help']:
                assert shown(entry), screen.text()
            key(ESC)
            wait_for(lambda: not shown('Keys'))
            quit_ui()
        elif mode == 'push':
            update = {'sessionUpdate':'agent_message_chunk','messageId':'m1','content':{'type':'text','text':'PUSHED_HELLO'}}
            entries.append({'at':1,'update':update})
            event('w1', {'type':'update','data':update})
            wait_for(lambda: shown('PUSHED_HELLO'))
            first = subscribers[0]
            first.shutdown(socket.SHUT_RDWR)
            first.close()
            wait_for(lambda: calls.count('events.subscribe') == 2 and calls.count('transcript.get') == 2)
            wait_for(lambda: shown('PUSHED_HELLO') and not shown('Disconnected'))
            assert not shown('PUSHED_HELLOPUSHED_HELLO'), screen.text()
            send(subscribers[-1], {'method':'lagged'})
            wait_for(lambda: calls.count('events.subscribe') == 3 and calls.count('transcript.get') == 3)
            send(subscribers[-1], {'method':'resync', 'params':{'id':'w1'}})
            wait_for(lambda: calls.count('transcript.get') == 4)
            busy = rows()[1]
            busy['status'] = 'thinking'
            push('row', busy)
            wait_for(lambda: shown('thinking'))
            key(b'j')
            wait_for(lambda: calls.count('transcript.get') == 5 and shown('w2 Pi'))
            collect(.8)
            assert calls.count('agents.list') == 3 and calls.count('requests.list') == 3, calls
            assert calls.count('transcript.get') == 5, calls
            quit_ui()
        elif mode.startswith('graphics'):
            text = lambda: bytes(buf).decode('utf-8','replace')
            if mode == 'graphics':
                # The image and the diagram are transmitted, then drawn as placeholders.
                wait_for(lambda: buf.count(b'\x1b_Ga=T,U=1,f=100,') >= 2, 30)
                wait_for(lambda: '\U0010EEEE' in text())
                assert b'\x1b_Ga=T,U=1,f=100,t=d,i=' in buf and b',q=2,' in buf
            else:
                wait_for(lambda: shown('[image: image/png 1×1]') and shown('Start'), 30)
                assert b'\x1b_Ga=' not in buf and '\U0010EEEE' not in text(), 'graphics without confirmation'
            # Replies after the timeout must not become editor input, but
            # genuine keys on both sides (even reply-like text) must survive.
            expected = 'plain'
            if mode == 'graphics-late':
                key(b'ibefore=31;OK')
                key(b'\x1b_Gi=31;', .05)
                key(b'OK\x1b\\after\r')
                expected = 'before=31;OKafter'
            elif mode == 'graphics-split-late':
                key(b'K\x1b\\iplain\r')
            elif mode == 'graphics-split-da1':
                key(b'22;', .02)
                key(b'52ciplain\r')
            elif mode == 'graphics-abandoned-apc':
                key(b'iplain123', .35)
                key(b'\r')
                expected = 'plain123'
            else:
                key(b'iplain\r')
            wait_for(lambda: len(sent) == 1)
            assert sent[0]['text'] == expected, sent
            wait_for(lambda: shown('Message accepted'))
            quit_ui()
        elif mode == 'attach-quit':
            key(b' a')
            wait_for(lambda: len(begins)==1)
            key(b'q')
        wait_exit()
        if mode == 'backspace':
            assert buf.count(b'\x1b[>7u') == buf.count(b'\x1b[<1u') == 2, 'keyboard flag stack not restored'
        if mode == 'attach-quit':
            notice = bytes(buf).decode('utf-8','replace')
            assert 'lease `releasing`' in notice and '`demi attach w1`' in notice, notice
            assert 'restarts first, it keeps waiting' in notice, notice
            assert 'parked' not in notice and 'demi resume' not in notice, notice
finally:
    release.set(); interrupt_release.set(); done.set()
    for gate in control_releases: gate.set()
    if status is None:
        try: os.kill(pid,signal.SIGKILL)
        except ProcessLookupError: pass
        os.waitpid(pid,0)
    for c in connections:
        try: c.shutdown(socket.SHUT_RDWR)
        except OSError: pass
        c.close()
    listener.close(); os.close(fd)
"#
);

fn adversarial_pty(case: &str) {
    let world = World::socket_only();
    let jj_config = world.path("jj.toml");
    fs::write(
        &jj_config,
        r#"[user]
name = "TUI fake test"
email = "tui@example.invalid"

[snapshot]
auto-update-stale = false
"#,
    )
    .unwrap();
    let output = world
        .cmd("python3")
        // This peer uses its root as HOME/cwd, unlike the real-daemon PTYs.
        .env("HOME", world.path(""))
        .env("XDG_STATE_HOME", world.path("state"))
        .env("XDG_DATA_HOME", world.path("data"))
        .env("XDG_CONFIG_HOME", world.path("config"))
        .env("JJ_CONFIG", &jj_config)
        .env("DEMI_BIN", BIN)
        .env("PTY_CASE", case)
        .env("EDITOR", "true")
        .env("TERM", "xterm-256color")
        .args(["-c", ADVERSARIAL_PTY])
        .current_dir(world.path(""))
        .output()
        .expect("Python standard-library PTY required");
    assert!(
        output.status.success(),
        "{case}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_new_question_rings_the_bell_once_and_help_is_an_overlay() {
    adversarial_pty("bell");
}

#[test]
fn kitty_title_tracks_open_requests_and_is_cleared_on_exit() {
    adversarial_pty("kitty");
}

#[test]
fn snapshot_race_keeps_rows_and_inbox_pushes_that_arrive_during_the_list_fetch() {
    adversarial_pty("snapshot-race");
}

#[test]
fn backspace_bytes_and_protocol_repeats_edit_once_per_event_across_terminal_suspend() {
    adversarial_pty("backspace");
}

#[test]
fn freshly_typed_gw_selects_a_whole_word_and_changes_it_before_send() {
    adversarial_pty("gw");
}

#[test]
fn bracketed_paste_never_sends_and_idle_ui_does_not_redraw() {
    adversarial_pty("paste");
}
#[test]
fn hung_daemon_still_allows_q_and_restores_raw_mode() {
    adversarial_pty("hung");
}
#[test]
fn pending_send_keeps_new_draft_and_never_duplicates() {
    adversarial_pty("pending");
}
#[test]
fn footer_spinner_animates_silent_requests_and_active_turns_then_clears() {
    adversarial_pty("spinner");
}
#[test]
fn inbox_refresh_resets_removed_request_draft_and_external_editor_redraws() {
    adversarial_pty("inbox");
}
#[test]
fn inbox_cancel_and_interrupt_bind_to_request_and_brackets_are_literal() {
    adversarial_pty("cancel");
}

#[test]
fn inbox_pending_editor_command_gets_question_mark_before_help() {
    adversarial_pty("inbox-help");
}
#[test]
fn help_mouse_events_cannot_change_the_selected_interrupt_target() {
    adversarial_pty("help-mouse");
}

#[test]
fn push_transcript_rows_focus_and_reconnect_do_not_poll_or_duplicate() {
    adversarial_pty("push");
}

#[test]
fn pending_attach_keeps_pushes_flowing_and_ctrl_c_interrupts_its_wait() {
    adversarial_pty("attach");
}
#[test]
fn kitty_graphics_answered_places_images_and_diagrams() {
    adversarial_pty("graphics");
}
#[test]
fn kitty_graphics_da1_only_keeps_text_placeholders() {
    adversarial_pty("graphics-da1");
}
#[test]
fn kitty_graphics_silent_terminal_keeps_text_placeholders() {
    adversarial_pty("graphics-silent");
}
#[test]
fn kitty_graphics_late_reply_preserves_real_editor_input() {
    adversarial_pty("graphics-late");
}
#[test]
fn kitty_graphics_reply_split_across_timeout_does_not_leak() {
    adversarial_pty("graphics-split-late");
}
#[test]
fn kitty_graphics_split_da1_is_consumed_without_interleaved_keys() {
    adversarial_pty("graphics-split-da1");
}
#[test]
fn kitty_graphics_abandoned_da1_preserves_owner_input() {
    adversarial_pty("graphics-abandoned-da1");
}
#[test]
fn kitty_graphics_abandoned_apc_replays_owner_input_while_idle() {
    adversarial_pty("graphics-abandoned-apc");
}

#[test]
fn quitting_during_an_attach_wait_explains_the_retained_lease() {
    adversarial_pty("attach-quit");
}

#[test]
fn tui_sends_from_editor_and_restores_the_terminal() {
    let world = World::new();
    let repo = world.path("work/repo");
    let init = world
        .cmd("jj")
        .args(["git", "init", "--colocate", repo.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "jj init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    fs::write(repo.join("a.txt"), "base contents\n").unwrap();
    world.jj(&repo, &["commit", "-m", "base"]);
    world.jj(&repo, &["bookmark", "create", "main", "-r", "@-"]);

    let task = format!(
        "fake:{}",
        serde_json::json!({
            "tools": [{"name":"ask_user_question", "args":{}, "result":"answered", "ask":{
                "method":"select", "title":"Pick a colour", "options":["red", "blue"]
            }}],
            "reply":"thanks"
        })
    );
    world.ok(&[
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "main",
        &task,
    ]);
    let end = Instant::now() + WAIT;
    loop {
        let rows = world.rows();
        if rows
            .iter()
            .any(|r| r["name"] == "w1" && r["openRequests"] == 1)
        {
            break;
        }
        assert!(Instant::now() < end, "fake agent question did not open");
        std::thread::sleep(Duration::from_millis(40));
    }
    let workspace = PathBuf::from(world.rows()[0]["cwd"].as_str().unwrap());
    assert!(
        workspace.starts_with(world.path("home/data/demi/workspaces")),
        "expected isolated workspace, got {workspace:?}"
    );
    let jj_before = world.jj(&workspace, &["status"]);
    assert!(
        jj_before.contains("no changes"),
        "unexpected baseline: {jj_before}"
    );

    let driver = concat!(
        r#"
import codecs, fcntl, os, pty, re, select, signal, struct, subprocess, sys, termios, time
binary = os.environ['DEMI_BIN']
pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary], os.environ.copy())
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 28, 110, 0, 0))
"#,
        pty_screen!(),
        r#"
screen = Screen()
buf = bytearray()
def collect(until, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        ready, _, _ = select.select([fd], [], [], 0.08)
        if ready:
            try:
                data = os.read(fd, 65536)
            except OSError:
                return False
            if not data:
                return False
            buf.extend(data)
            screen.feed(data)
            if until in buf:
                return True
    return False
if not collect(b'w1', 12):
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    print('TUI did not render the agent tree', file=sys.stderr)
    sys.exit(2)
# Escape is sent in the kitty CSI u form the TUI enables, so a following
# key can never be read as Alt+key, however the bytes are batched.
esc = b'\x1b[27u'
# Open the inbox and accept the first single-select option.
def until_cli(args, predicate):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        out = subprocess.run([binary] + args, capture_output=True, text=True).stdout
        if predicate(out):
            return
        collect(b'__never__', 0.1)
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    print('timed out waiting for demi %r: %r' % (args, out[-500:]), file=sys.stderr)
    sys.exit(2)
os.write(fd, b'r\r')
until_cli(['inbox'], lambda out: out.strip() == '')
# Return to the tree, select the worker, then use the direct input shortcut.
os.write(fd, esc + b'j' + b'i' + b'message from pty\r')
# The send must land before q, which would drop a still-queued request.
until_cli(['show', 'w1'], lambda out: 'message from pty' in out)
# Its completion clears the draft and puts the input back in Insert; an
# Esc sent before the TUI handled it would be undone.
deadline = time.monotonic() + 10
while 'Message accepted' not in screen.text():
    if time.monotonic() >= deadline:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
        print('TUI did not report the send accepted', file=sys.stderr)
        sys.exit(2)
    collect(b'__never__', 0.1)
os.write(fd, esc + esc + b'q')
deadline = time.monotonic() + 8
status = None
done = False
while time.monotonic() < deadline:
    got, status = os.waitpid(pid, os.WNOHANG)
    if got == pid:
        done = True
        break
    collect(b'__never__', 0.1)
if not done:
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    print('TUI did not exit after q')
    sys.exit(3)
# Flush bytes written during shutdown.
try:
    while True:
        ready, _, _ = select.select([fd], [], [], 0.05)
        if not ready: break
        data = os.read(fd, 65536)
        if not data: break
        buf.extend(data)
except OSError:
    pass
sys.stdout.buffer.write(buf)
if status is None or not os.WIFEXITED(status) or os.WEXITSTATUS(status) != 0:
    print('TUI exited unsuccessfully', file=sys.stderr)
    sys.exit(4)
if b'\x1b[?1049l' not in buf:
    print('alternate screen was not restored', file=sys.stderr)
    sys.exit(5)
"#
    );
    let out = world
        .cmd("python3")
        .current_dir(&workspace)
        .arg("-c")
        .arg(driver)
        .env("DEMI_BIN", BIN)
        .output()
        .expect("python3 with stdlib pty is required for this test");
    assert!(
        out.status.success(),
        "PTY driver failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("w1"),
        "tree wasn't rendered"
    );

    let end = Instant::now() + WAIT;
    let mut show = String::new();
    while Instant::now() < end {
        show = world.ok(&["show", "w1"]);
        if show.contains("ok: message from pty") && show.contains("thanks") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        show.contains("message from pty")
            && show.contains("ok: message from pty")
            && show.contains("thanks"),
        "TUI input didn't reach the fake harness: {show}"
    );
    assert_eq!(world.jj(&workspace, &["status"]), jj_before);
    assert_eq!(
        fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "base contents\n"
    );
}

#[test]
fn tui_starts_the_global_director_and_fresh_sessions_preserve_children_and_history() {
    global_director_journey("director");
    global_director_journey("Demi");
}

fn global_director_journey(director_name: &str) {
    let world = World::new();
    if director_name != "director" {
        let config = world.path("home/config/demi/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(config, "[director]\nname = 'Demi'\n").unwrap();
    }
    let driver = concat!(
        r#"
import codecs, fcntl, json, os, pty, re, select, signal, struct, subprocess, sys, termios, time
binary = os.environ['DEMI_BIN']
pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary], os.environ.copy())
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 28, 140, 0, 0))
"#,
        pty_screen!(),
        r#"
screen = Screen(28, 140)
director_name = os.environ['DEMI_TEST_DIRECTOR_NAME']
output = bytearray()
ansi = re.compile(rb'\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07]*(?:\x07|\x1b\\)')
def plain(): return ansi.sub(b'', bytes(output))
def pump(timeout=.05):
    ready, _, _ = select.select([fd], [], [], timeout)
    if ready:
        try: data = os.read(fd, 65536)
        except OSError: return
        if not data: return
        output.extend(data)
        screen.feed(data)
def fail(why):
    try: os.kill(pid, signal.SIGKILL)
    except ProcessLookupError: pass
    try: os.waitpid(pid, 0)
    except ChildProcessError: pass
    raise AssertionError(why + '\n' + screen.text())
def wait_director(timeout=12):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        pump()
        rows = subprocess.run([binary, 'ls', '--json'], capture_output=True, text=True)
        try: idle = any(r['role'] == 'director' and r['status'] == 'idle' for r in json.loads(rows.stdout))
        except Exception: idle = False
        if ('D ' + director_name).encode() in plain() and idle: return
    fail('TUI did not show an idle director with its mark/name')
def wait_reply(timeout=12):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        pump(.1)
        show = subprocess.run([binary, 'show', director_name], capture_output=True, text=True)
        if any(line.strip() == 'director reply' for line in show.stdout.splitlines()): return
    fail('the director did not send a reply')
wait_director()
# Startup selection is proved by sending without navigating: the selected row
# must be the global director, not a worker or an empty TUI.
os.write(fd, b'i' + b'fake:{"reply":"director reply"}' + b'\r')
wait_reply()
# The send's completion clears the draft and puts the input back in Insert;
# an Esc sent before the TUI handled it would be undone.
end = time.monotonic() + 10
while 'Message accepted' not in screen.text():
    if time.monotonic() >= end: fail('TUI did not report the send accepted')
    pump(.1)
# Esc to Normal, Esc to the tree, then quit.
os.write(fd, b'\x1b[27u\x1b[27uq')
end = time.monotonic() + 8
while time.monotonic() < end:
    got, status = os.waitpid(pid, os.WNOHANG)
    if got == pid:
        if os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0: sys.exit(0)
        fail('TUI exited unsuccessfully')
    pump(.1)
got, status = os.waitpid(pid, os.WNOHANG)
if got == pid:
    if os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0: sys.exit(0)
    fail('TUI exited after q with status %r' % status)
try: os.kill(pid, signal.SIGKILL)
except ProcessLookupError: pass
try: os.waitpid(pid, 0)
except ChildProcessError: pass
fail('TUI did not exit after q')
"#
    );
    let out = world
        .cmd("python3")
        .arg("-c")
        .arg(driver)
        .env("DEMI_BIN", BIN)
        .env("DEMI_TEST_DIRECTOR_NAME", director_name)
        .output()
        .expect("python3 with stdlib pty is required for this test");
    assert!(
        out.status.success(),
        "PTY director {director_name} workflow failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let old = world
        .rows()
        .into_iter()
        .find(|row| row["role"] == "director")
        .expect("the TUI creates one director");
    let old_id = old["id"].as_str().unwrap().to_owned();
    let session = world.path(&format!(
        "home/data/demi/pi-sessions/{old_id}/{old_id}.jsonl"
    ));
    let old_history = fs::read(&session).expect("fake Pi persisted director history");
    let socket = world.path("rt/demid.sock");
    let task = r#"fake:{"reply":"child ready"}"#;
    let child = world
        .cmd(BIN)
        .args(["dispatch", "--cwd"])
        .arg(world.path("work"))
        .args(["--name", "director-child", task])
        .env("DEMI_AGENT_ID", &old_id)
        .env("DEMI_SOCKET", socket)
        .output()
        .unwrap();
    assert!(
        child.status.success(),
        "director child dispatch: {}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    let mut children = world.rows();
    let until = Instant::now() + WAIT;
    while !children.iter().any(|row| row["name"] == "director-child") {
        assert!(
            Instant::now() < until,
            "child was not created: {children:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
        children = world.rows();
    }
    let child_id = children
        .iter()
        .find(|row| row["name"] == "director-child")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        children.iter().find(|row| row["id"] == old_id).unwrap()["id"],
        old_id
    );
    assert!(
        world
            .ok(&["director", "new"])
            .contains("fresh director session")
    );

    let end = Instant::now() + WAIT;
    let mut rows = world.rows();
    while !rows
        .iter()
        .any(|row| row["role"] == "director" && row["status"] == "idle")
    {
        assert!(
            Instant::now() < end,
            "fresh director did not become idle: {rows:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
        rows = world.rows();
    }
    let directors: Vec<_> = rows
        .iter()
        .filter(|row| row["role"] == "director")
        .collect();
    assert_eq!(
        directors.len(),
        1,
        "replacement never duplicates the director"
    );
    let new = directors[0];
    assert_ne!(new["id"], old_id);
    assert_eq!(new["name"], director_name);
    assert_eq!(new["depth"], 0);
    assert_eq!(new["parentId"], Value::Null);
    assert_eq!(new["workspaceId"], Value::Null);
    assert_eq!(
        new["cwd"],
        world
            .path("home/data/demi/director")
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(new["status"], "idle");

    let retired = rows.iter().find(|row| row["id"] == old_id).unwrap();
    assert_eq!(retired["role"], "worker");
    assert_eq!(retired["parentId"], Value::Null);
    assert_eq!(retired["depth"], 1);
    assert_eq!(retired["lifecycle"]["state"], "stopped");
    let child = rows.iter().find(|row| row["id"] == child_id).unwrap();
    assert_eq!(child["parentId"], new["id"]);
    assert_eq!(child["depth"], 1);
    assert_eq!(fs::read(&session).unwrap(), old_history);
    assert!(
        world
            .ok(&["show", &old_id])
            .lines()
            .any(|line| line.trim() == "director reply"),
        "retired director transcript remains readable"
    );
}

#[test]
fn tui_completes_slash_commands_opens_model_picker_and_retains_refused_draft() {
    let world = World::new();
    let driver = r#"
import os, pathlib, pty, select, signal, struct, subprocess, sys, termios, time
binary = os.environ['DEMI_BIN']
pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary], os.environ.copy())
fcntl = __import__('fcntl')
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 28, 100, 0, 0))
buf = bytearray()
def collect(duration=.08):
    end = time.monotonic() + duration
    while time.monotonic() < end:
        ready, _, _ = select.select([fd], [], [], .02)
        if ready:
            try: data = os.read(fd, 65536)
            except OSError: return
            if not data: return
            buf.extend(data)
def wait_for(predicate, timeout=10):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate(): return
        collect(.04)
    raise AssertionError(('timeout', bytes(buf)[-4000:]))
def cli(args):
    return subprocess.run([binary] + args, capture_output=True, text=True, env=os.environ.copy())
def director_idle():
    result = cli(['ls', '--json'])
    return any(r['role'] == 'director' and r['status'] == 'idle' for r in __import__('json').loads(result.stdout))
try:
    wait_for(lambda: b'D director' in buf and director_idle())
    director = next(r for r in __import__('json').loads(cli(['ls', '--json']).stdout) if r['role'] == 'director')
    log = pathlib.Path(os.environ['XDG_STATE_HOME']) / 'demi/agents' / director['id'] / 'events.1.log'
    def log_has(needle):
        try: return needle in log.read_text()
        except FileNotFoundError: return False
    os.write(fd, b'i/com')
    collect(.2)
    os.write(fd, b'\t')
    collect(.2)
    os.write(fd, b'\t')
    collect(.1)
    os.write(fd, b'\r')
    wait_for(lambda: log_has('"type":"compact"'))
    wait_for(lambda: log_has('"type":"compaction_end"'))
    collect(.3)
    os.write(fd, b'/model\r')
    wait_for(lambda: b'fake/fake-1' in buf and b'fake/fake-2' in buf)
    os.write(fd, b'\x1b[B\r')
    wait_for(lambda: log_has('"type":"set_model"') and log_has('"modelId":"fake-2"'))
    result = cli(['model', 'director'])
    assert result.returncode == 0 and 'fake/fake-2' in result.stdout, (result.stdout, result.stderr)
    compact = subprocess.Popen([binary, 'compact', 'director'], env=os.environ.copy(),
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    # Wait for the new compaction, not the earlier completed one.
    wait_for(lambda: log.read_text().count('"type":"compaction_start"') == 2)
    os.write(fd, b'preserved draft\r')
    wait_for(lambda: b'currently compacting' in buf)
    stdout, stderr = compact.communicate(timeout=10)
    assert compact.returncode == 0, (stdout, stderr)
    os.write(fd, b'\r')
    def delivered():
        result = cli(['show', 'director'])
        return result.returncode == 0 and '> preserved draft' in result.stdout and 'ok: preserved draft' in result.stdout
    wait_for(delivered)
    os.kill(pid, signal.SIGTERM)
    _, status = os.waitpid(pid, 0)
    assert os.WIFSIGNALED(status) and os.WTERMSIG(status) == signal.SIGTERM, status
except Exception:
    try: os.kill(pid, signal.SIGKILL)
    except ProcessLookupError: pass
    os.waitpid(pid, 0)
    raise
"#;
    // The draft must reach demid while the second compaction runs; under
    // load, typing it can outlast the default 500 ms compaction.
    let output = world
        .cmd("python3")
        .args(["-c", driver])
        .env("DEMI_BIN", BIN)
        .env("DEMI_FAKE_COMPACT_DELAY_MS", "3000")
        .output()
        .expect("Python standard-library PTY required");
    assert!(
        output.status.success(),
        "PTY driver failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn tui_path_popup_scroll_click_and_insert_keep_displayed_row_mapping_in_both_layouts() {
    for width in [60, 120] {
        let world = World::new();
        fs::create_dir(world.path("work/paths")).unwrap();
        for name in [
            "c00", "c01", "c02", "c03", "c04", "c05", "c06", "c07", "c08", "c09", "c10", "c11",
        ] {
            fs::write(world.path("work/paths").join(name), "").unwrap();
        }
        let driver = concat!(
            r#"
import codecs, fcntl, json, os, pathlib, pty, re, select, signal, struct, subprocess, termios, time
binary, width = os.environ['DEMI_BIN'], int(os.environ['PTY_WIDTH'])
pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary], os.environ.copy())
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 28, width, 0, 0))
"#,
            pty_screen!(),
            r#"
screen = Screen(rows=28, cols=width)
def collect(duration=.08):
    end = time.monotonic() + duration
    while time.monotonic() < end:
        ready, _, _ = select.select([fd], [], [], .02)
        if ready:
            try: data = os.read(fd, 65536)
            except OSError: return
            if not data: return
            screen.feed(data)
def wait_for(predicate, timeout=15):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate(): return
        collect(.04)
    raise AssertionError(('timeout', screen.text()))
def cli(args):
    return subprocess.run([binary] + args, capture_output=True, text=True, env=os.environ.copy())
def director_idle():
    result = cli(['ls', '--json'])
    return result.returncode == 0 and any(r['role'] == 'director' and r['status'] == 'idle' for r in json.loads(result.stdout))
try:
    wait_for(lambda: 'director' in screen.text() and director_idle())
    os.write(fd, b'i@./paths/')
    wait_for(lambda: ' Files ' in screen.text() and ' ./paths/c07 ' in screen.text())
    os.write(fd, b'\x1b[B' * 9)
    wait_for(lambda: ' ./paths/c09 ' in screen.text() and ' ./paths/c00 ' not in screen.text())
    rows = screen.text().splitlines()
    first = next(i for i, line in enumerate(rows) if ' ./paths/c02 ' in line)
    left = 0 if width == 60 else 40
    assert [rows[first + i][left+1:width-1].rstrip() for i in range(8)] == [' ./paths/c%02d' % i for i in range(2, 10)], rows
    # Third visible row is match four, not match two or six. SGR mouse is
    # one-based; click and complete through the same public terminal boundary.
    click_row = first + 2
    click_column = rows[click_row].index(' ./paths/c04 ') + 3
    os.write(fd, ('\x1b[<0;%d;%dM' % (click_column + 1, click_row + 1)).encode())
    os.write(fd, b'\t')
    wait_for(lambda: ' Files ' not in screen.text())
    os.write(fd, b'\r')
    expected = '@' + str(pathlib.Path.cwd()) + '/./paths/c04'
    def delivered():
        result = cli(['show', 'director'])
        return result.returncode == 0 and '> ' + expected in result.stdout and 'ok: ' + expected in result.stdout
    wait_for(delivered)
    os.kill(pid, signal.SIGTERM)
    _, status = os.waitpid(pid, 0)
    assert os.WIFSIGNALED(status) and os.WTERMSIG(status) == signal.SIGTERM, status
except Exception:
    try: os.kill(pid, signal.SIGKILL)
    except ProcessLookupError: pass
    os.waitpid(pid, 0)
    raise
finally:
    os.close(fd)
"#
        );
        let output = world
            .cmd("python3")
            .args(["-c", driver])
            .env("DEMI_BIN", BIN)
            .env("PTY_WIDTH", width.to_string())
            .output()
            .expect("Python standard-library PTY required");
        assert!(
            output.status.success(),
            "path-popup PTY width {width}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn tui_defers_a_slash_command_until_the_slow_catalog_arrives() {
    let world = World::new();
    let driver = r#"
import json, os, pathlib, pty, select, signal, struct, subprocess, termios, time
binary = os.environ['DEMI_BIN']
pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary], os.environ.copy())
__import__('fcntl').ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 28, 120, 0, 0))
buf = bytearray()
def collect(duration=.08):
    end = time.monotonic() + duration
    while time.monotonic() < end:
        ready, _, _ = select.select([fd], [], [], .02)
        if ready:
            try: data = os.read(fd, 65536)
            except OSError: return
            if not data: return
            buf.extend(data)
def wait_for(predicate, timeout=15):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate(): return
        collect(.04)
    raise AssertionError(('timeout', bytes(buf)[-4000:]))
def cli(args):
    return subprocess.run([binary] + args, capture_output=True, text=True, env=os.environ.copy())
def director():
    rows = json.loads(cli(['ls', '--json']).stdout or '[]')
    return next((r for r in rows if r['role'] == 'director'), None)
try:
    wait_for(lambda: b'D director' in buf and (director() or {}).get('status') == 'idle')
    log = pathlib.Path(os.environ['XDG_STATE_HOME']) / 'demi/agents' / director()['id'] / 'events.1.log'
    def lines():
        try: return log.read_text().splitlines()
        except FileNotFoundError: return []
    # Submit while the TUI's catalog request is still outstanding at the fake.
    wait_for(lambda: any('"type":"get_commands"' in line for line in lines()))
    assert not any('"command":"get_commands"' in line for line in lines()), 'catalog answered too early'
    os.write(fd, b'i/session\r')
    # ratatui redraws only changed cells, so match a word unique to the hint.
    wait_for(lambda: b'arrive' in buf)
    wait_for(lambda: any('"type":"get_session_stats"' in line for line in lines()))
    order = lines()
    answered = next(i for i, line in enumerate(order) if '"command":"get_commands"' in line)
    stats = next(i for i, line in enumerate(order) if '"type":"get_session_stats"' in line)
    assert answered < stats, 'the command ran before its catalog arrived'
    collect(.5)
    assert not any('"message":"/session' in line for line in lines()), 'the built-in reached the model'
    shown = cli(['show', 'director']).stdout
    assert '> /session' not in shown and 'ok: /session' not in shown, shown
    os.kill(pid, signal.SIGTERM)
    os.waitpid(pid, 0)
except Exception:
    try: os.kill(pid, signal.SIGKILL)
    except ProcessLookupError: pass
    os.waitpid(pid, 0)
    raise
"#;
    let output = world
        .cmd("python3")
        .args(["-c", driver])
        .env("DEMI_BIN", BIN)
        .env("DEMI_FAKE_COMMANDS_DELAY_MS", "3000")
        .output()
        .expect("Python standard-library PTY required");
    assert!(
        output.status.success(),
        "PTY driver failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn tui_parks_kills_with_confirmation_resumes_and_resumes_all() {
    let world = World::new();
    for _ in 0..4 {
        world.ok(&["dispatch", "hi"]);
    }
    let end = Instant::now() + WAIT;
    while !world
        .rows()
        .iter()
        .all(|r| r["lifecycle"]["state"] == "running" && r["status"] == "idle")
    {
        assert!(
            Instant::now() < end,
            "agents never idle: {:?}",
            world.rows()
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // A tiny screen model (cursor moves and text only): ratatui writes only
    // changed cells, so the raw byte stream never holds whole status lines.
    let driver = r#"
import fcntl, json, os, pty, re, select, signal, struct, subprocess, sys, termios, time
binary = os.environ['DEMI_BIN']
pid, fd = pty.fork()
if pid == 0:
    os.execve(binary, [binary], os.environ.copy())
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack('HHHH', 28, 140, 0, 0))
grid, cur, pending = {}, [0, 0], ''
token = re.compile(r'\x1b\[([0-9;?<>=]*)[ -/]*([@-~])|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b.|[^\x1b]', re.S)
def feed(text):
    global pending
    text = pending + text
    pos = 0
    for m in token.finditer(text):
        if m.start() != pos: break
        if m.group(0).startswith('\x1b') and m.end() == len(text) and not m.group(2): break
        pos = m.end()
        if m.group(2) == 'H':
            parts = [int(p) if p.isdigit() else 1 for p in (m.group(1) or '1;1').split(';')] + [1]
            cur[0], cur[1] = parts[0] - 1, parts[1] - 1
        elif m.group(2) == 'J' and m.group(1) == '2':
            grid.clear()
        elif not m.group(0).startswith('\x1b') and m.group(0) not in '\r\n':
            grid[(cur[0], cur[1])] = m.group(0)
            cur[1] += 1
    pending = text[pos:]
decoder = __import__('codecs').getincrementaldecoder('utf-8')('replace')
def screen():
    return '\n'.join(''.join(grid.get((r, c), ' ') for c in range(140)) for r in range(28))
def pump(t):
    ready, _, _ = select.select([fd], [], [], t)
    if ready:
        data = os.read(fd, 65536)
        if not data: raise SystemExit('TUI exited early')
        feed(decoder.decode(data))
def fail(why):
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
    print(why + '\n' + screen(), file=sys.stderr)
    sys.exit(2)
def wait_screen(text, timeout=10):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        pump(.05)
        if text in screen(): return
    fail('never showed %r' % text)
def rows():
    out = subprocess.run([binary, 'ls', '--json'], capture_output=True, text=True).stdout
    return {r['name']: r for r in json.loads(out)}
def wait_state(name, state, timeout=10):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        r = rows()[name]
        if r['lifecycle']['state'] == state and (state != 'running' or r['status'] == 'idle'): return
        pump(.1)
    fail('%s never %s: %r' % (name, state, rows()[name]))
def crash(name):
    id = rows()[name]['id']
    out = subprocess.run(['pgrep', '-f', '^[^ ]+ fake-pi --mode rpc --session .*' + id], capture_output=True, text=True).stdout
    os.kill(int(out.split()[0]), signal.SIGKILL)
    wait_state(name, 'interrupted')
wait_screen('w4')
os.write(fd, b'j s')
wait_state('w1', 'parked')
wait_screen('Parked w1')
os.write(fd, b'j x')
wait_screen('Kill w2? It ends the process now. y confirms')
os.write(fd, b'n')
wait_screen('Kill w2 cancelled')
if rows()['w2']['lifecycle']['state'] != 'running': fail('cancelled kill stopped w2')
os.write(fd, b' xy')
wait_state('w2', 'stopped')
wait_screen('Killed w2')
os.write(fd, b'k xy')
wait_state('w1', 'stopped')
wait_screen('Killed w1')
crash('w3')
crash('w4')
os.write(fd, b'jj R')
wait_state('w3', 'running')
wait_screen('Resumed w3')
os.write(fd, b' R')
wait_screen('Resume w3 refused: ')
crash('w3')
os.write(fd, b' \x12')
wait_state('w3', 'running')
wait_state('w4', 'running')
wait_screen('Resumed all 2 interrupted agents')
if rows()['w1']['lifecycle']['state'] != 'stopped': fail('resume all touched a stopped agent')
os.write(fd, b'q')
end = time.monotonic() + 8
while time.monotonic() < end:
    got, status = os.waitpid(pid, os.WNOHANG)
    if got == pid:
        sys.exit(0 if os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0 else 4)
    try: pump(.1)
    except (OSError, SystemExit): time.sleep(.05)
fail('TUI did not exit after q')
"#;
    let out = world
        .cmd("python3")
        .arg("-c")
        .arg(driver)
        .env("DEMI_BIN", BIN)
        .output()
        .expect("python3 with stdlib pty is required for this test");
    assert!(
        out.status.success(),
        "PTY driver failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
