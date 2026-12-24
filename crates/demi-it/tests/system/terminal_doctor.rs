//! Built CLI with a synthetic terminal. The Python peer owns a separate
//! session so it can put the CLI in a background group and inspect the exact
//! slave termios and inherited file description after it exits.
use crate::common::{BIN, World};

fn peer(scenario: &str) {
    let world = World::socket_only();
    let output = world
        .cmd("python3")
        .args(["-c", &format!("{DRIVER}\n{scenario}"), BIN])
        .env("TERM", "xterm-256color")
        .env("NO_COLOR", "1")
        .output()
        .expect("Python 3 standard-library PTY support");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!world.runtime().exists());
    assert!(!world.path("home/state").exists());
}

const DRIVER: &str = r#"
import fcntl, os, pty, re, select, signal, struct, subprocess, sys, termios, time
os.setsid()
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 24, 120, 0, 0))
assert os.tcgetpgrp(slave) == os.getpgrp()
osc, st, da = b'\x1b]', b'\x1b\\', b'\x1b[?62;4;22c'
status = osc + b'7501;?' + st
end = b'\x1b[c'
queries = re.compile(re.escape(status + osc + b'99;i=') + rb'([a-zA-Z0-9+_.-]+)' +
    re.escape(b':p=?;' + st + b'\x1b[?5522$p' + osc + b'72;t=q:i=') + rb'([1-9][0-9]*)' + re.escape(st + end))

def run(reply=None, *, env={}, stdin=slave, stdout=slave, background=False, relay=False, expected=0):
    attrs = termios.tcgetattr(slave)
    flags = fcntl.fcntl(slave, fcntl.F_GETFL)
    data = bytearray()
    deadline = time.monotonic() + 3
    cmd = [sys.argv[1], 'repair', 'doctor']
    with subprocess.Popen(cmd, stdin=stdin, stdout=stdout, stderr=subprocess.PIPE,
            env={**os.environ, **env}, preexec_fn=os.setpgrp if background else None) as p:
        sent = False
        try:
            while True:
                assert time.monotonic() < deadline, bytes(data)
                if not select.select([master], [], [], .02)[0]:
                    if p.poll() is not None: break
                    continue
                data.extend(os.read(master, 65536))
                if not sent and end in data:
                    assert reply is not None, bytes(data)
                    assert b'wait before typing' in data.split(status, 1)[0], bytes(data)
                    assert not termios.tcgetattr(slave)[3] & (termios.ECHO | termios.ICANON)
                    assert fcntl.fcntl(slave, fcntl.F_GETFL) == flags
                    if relay:
                        assert status + end in data, bytes(data)
                        reply()
                    else:
                        match = queries.search(data)
                        assert match, bytes(data)
                        reply(*match.groups())
                    sent = True
        finally:
            if p.poll() is None: p.kill()
        assert p.returncode == expected, (p.returncode, bytes(data))
        assert not p.stderr.read()
        if p.stdout: data.extend(p.stdout.read())
    assert termios.tcgetattr(slave) == attrs
    assert fcntl.fcntl(slave, fcntl.F_GETFL) == flags
    if reply:
        assert sent, bytes(data)
        data = data.replace(status + end, b'', 1) if relay else queries.sub(b'', data, count=1)
    assert b'\x1b' not in data, bytes(data) # no other controls or echoed replies
    if expected == 0:
        assert b'not running (no socket at this location)' in data
    return bytes(data)

def row(data, label, expected):
    assert re.search(rb'(?m)^ +'+re.escape(label)+rb': +'+re.escape(expected)+rb'\r?$', data), data
"#;

#[test]
fn only_capability_queries_and_matching_replies() {
    peer(
        r#"
for features, mode in [(b'', b'1'), (b':m=0;T=1', b'2')]:
    def reply(alert, drop):
        # Both Kitty's bare reply and the feature-bearing OSC 72 reply.
        os.write(master, osc + b'72;t=q:i=')
        time.sleep(.01)
        os.write(master, drop + features + st +
            osc + b'99;i=' + alert + b':p=?;a=focus,report:o=always,unfocused,invisible:u=0,1,2:' +
            b'p=title,body,?,close,icon,alive,buttons:c=1:w=1:s=system,silent,error,info,question,warn,warning' + st +
            osc + b'7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth' + st + da)
        time.sleep(.02)
        os.write(master, b'\x1b[?5522;' + mode + b'$y') # DECRPM, not fenced by DA1
    data = run(reply, env={'SSH_CONNECTION':'192.0.2.9 49152 192.0.2.10 22'})
    assert b'OSC 52 fallback' not in data
    for label in [b'Clipboard 5522', b'Drops 72', b'Desktop 99', b'Status 7501']:
        row(data, label, b'supported')
data = run(lambda *_: os.write(master, b'\x1b[?5522;3$y' + da))
row(data, b'Clipboard 5522', b'text writes only')
assert b'OSC 52 fallback' not in data
"#,
    );
}

#[test]
fn explicit_negatives_unanswered_queries_and_timeouts_are_distinct() {
    peer(
        r#"
def limited(alert, drop):
    os.write(master, b'\x1b[?5522;4$y' + osc + b'72;t=q:i=0' + st +
        osc + b'72;t=q:i=' + drop + b';garbage' + st +
        osc + b'99;p=?:i=' + alert + b';o=always,unfocused:p=title\x07' +
        osc + b'7501;?:states=idle,working' + st + da)
data = run(limited)
row(data, b'Clipboard 5522', b'unsupported')
row(data, b'Text copy', b'OSC 52 fallback (not tested; no receipt)')
row(data, b'Drops 72', b'not advertised before DA1')
row(data, b'Desktop 99', b'limited (no message body)')
row(data, b'Status 7501', b'limited (missing states or kinds)')

for when in [b'', b':o=always,invisible']:
    def no_unfocused(alert, drop):
        os.write(master, b'\x1b[?5522;2$y' + osc + b'99;i=' + alert + b':p=?;p=title,body' + when + st + da)
    row(run(no_unfocused), b'Desktop 99', b'limited (no o=unfocused)')

def stale(alert, drop):
    os.write(master, b'\x1b[?5523;2$y' + osc + b'99;i=stale:p=?;p=title,body:o=always' + st +
        b'\x1b[200~' + status + b'\x1b[201~' + da + status +
        osc + b'72;t=q:i=' + drop + st + osc + b'99;i=' + alert + b':p=?;p=title,body:o=unfocused' + st +
        b'\x1b[?5522;9$y')
data = run(stale)
row(data, b'Clipboard 5522', b'unverified (unrecognized mode)')
assert data.count(b'not advertised before DA1') == 2, data
row(data, b'Desktop 99', b'supported') # still inside the TUI's alert window

start = time.monotonic()
data = run(lambda *_: os.write(master, b'\x1b[>1;2c' + osc + b'7501;?')) # not DA1, incomplete OSC
assert data.count(b'unverified (timed out)') == 4, data
row(data, b'Text copy', b'OSC 52 fallback (not tested; no receipt)')
assert 1.9 < time.monotonic() - start < 3, data
"#,
    );
}

#[test]
fn slow_replies_use_the_tui_windows_and_do_not_reach_the_next_reader() {
    peer(
        r#"
def slow(alert, drop):
    time.sleep(.6) # alert window closed; drop and status still open
    os.write(master, osc + b'99;i=' + alert + b':p=?;p=title,body:o=unfocused' + st +
        osc + b'72;t=q:i=' + drop + st + status + da)
    time.sleep(.6) # only the mode report is outstanding
    os.write(master, b'\x1b[?5522;2$y')
data = run(slow)
row(data, b'Desktop 99', b'unverified (timed out)')
for label in [b'Clipboard 5522', b'Drops 72', b'Status 7501']:
    row(data, label, b'supported')
os.write(master, b'after\n')
assert select.select([slave], [], [], 1)[0] and os.read(slave, 1024) == b'after\n'
"#,
    );
}

#[test]
fn relay_only_checks_status_and_ineligible_paths_read_nothing() {
    peer(
        r#"
for route in ['TMUX', 'STY', 'MOSH_CONNECTION', 'ZELLIJ_SESSION_NAME', 'ZMX_SESSION']:
    data = run(lambda: os.write(master, status + da), env={route:'mock'}, relay=True)
    row(data, b'Status 7501', b'supported')
    assert b'possible relay' in data and not re.search(rb'Clipboard 5522|OSC 52|Drops 72|Desktop 99', data), data

other_master, other_slave = pty.openpty()
write_only = os.open(os.ttyname(slave), os.O_WRONLY)
for case in [dict(background=True), dict(stdin=other_slave), dict(stdout=subprocess.PIPE), dict(stdin=write_only),
             dict(stdin=subprocess.DEVNULL), dict(env={'TERM':'dumb'})]:
    data = run(**case)
    assert b'skipped' in data and b'Status 7501' not in data, data

r, w = os.pipe()
os.write(w, b'not a terminal\n')
os.close(w)
assert b'skipped' in run(stdin=r)
assert os.read(r, 1024) == b'not a terminal\n'
os.close(r)

saved = termios.tcgetattr(slave)
noncanonical = termios.tcgetattr(slave)
noncanonical[3] &= ~termios.ICANON
termios.tcsetattr(slave, termios.TCSANOW, noncanonical)
assert b'tty in use' in run()
termios.tcsetattr(slave, termios.TCSANOW, saved)

os.write(master, b'complete\n')
assert b'input pending' in run()
assert select.select([slave], [], [], 1)[0] and os.read(slave, 1024) == b'complete\n'

os.write(master, b'pending') # partial canonical input is not poll-readable yet
assert b'input pending' in run()
os.write(master, b'\n')
# A tty may deliver the retained partial line and the newline separately.
pending = b''
while not pending.endswith(b'\n'):
    assert select.select([slave], [], [], 1)[0]
    pending += os.read(slave, 64)
assert pending == b'pending\n', pending
"#,
    );
}

#[test]
fn interruption_restores_tty_before_signal_delivery() {
    peer(
        r#"
# The peer is in the foreground group too. Ignore our own Ctrl-C only
# after exec, so the CLI retains the normal SIGINT disposition.
signal.signal(signal.SIGINT, signal.SIG_DFL)
def interrupt(*_):
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    os.write(master, b'\x03')
run(interrupt, expected=-signal.SIGINT)
"#,
    );
}
