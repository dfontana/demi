"""Run `zmx attach ...` (or any argv) under a fake terminal, like a human's terminal would.

Usage: python3 ptyattach.py <seconds-before-detach> <transcript-file> -- argv...
Writes all client output to transcript-file, sends ctrl+\\ (0x1c) after N seconds
(N<0: never detach, just wait for exit), then reports how the client exited.
"""
import fcntl, os, pty, struct, sys, termios, time, select

secs = float(sys.argv[1])
out = open(sys.argv[2], "wb")
argv = sys.argv[sys.argv.index("--") + 1:]
pid, fd = pty.fork()
if pid == 0:
    os.execvp(argv[0], argv)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
t0 = time.time()
detached = False
while True:
    if secs >= 0 and not detached and time.time() - t0 > secs:
        os.write(fd, b"\x1c")
        detached = True
        print(f"[ptyattach] sent ctrl+\\ at {time.time()-t0:.1f}s", flush=True)
    r, _, _ = select.select([fd], [], [], 0.2)
    if r:
        try:
            data = os.read(fd, 65536)
        except OSError:
            data = b""
        if not data:
            break
        out.write(data)
        out.flush()
    wp, status = os.waitpid(pid, os.WNOHANG)
    if wp:
        break
_, status = os.waitpid(pid, 0) if not wp else (wp, status)
print(f"[ptyattach] client exited status={os.waitstatus_to_exitcode(status)} after {time.time()-t0:.1f}s", flush=True)
