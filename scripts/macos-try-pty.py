#!/usr/bin/env python3
"""How often are a program's last words lost when it ends at once?

    scripts/macos-try-pty.py rust/target/debug/tty_shim

Runs a short program in a terminal of its own, straight and through
tty_shim, with a reader that is quick and one that is a second late. Also:
does tty_shim end when its terminal goes away? Used on GitHub's Mac; it
changes nothing and may run on Linux too.
"""
import os
import pty
import signal
import sys
import time

SHIM = os.path.abspath(sys.argv[1])
SAY = ["/bin/sh", "-c", "printf 'the last words\\n'; exit 7"]


def spawn(argv):
    pid, fd = pty.fork()
    if pid == 0:
        os.execv(argv[0], argv)
    return pid, fd


def ended(pid, seconds):
    """Its exit code, or None when it still runs after that time."""
    end = time.time() + seconds
    while time.time() < end:
        got, status = os.waitpid(pid, os.WNOHANG)
        if got:
            return os.waitstatus_to_exitcode(status)
        time.sleep(0.01)
    return None


def words(argv, late):
    pid, fd = spawn(argv)
    time.sleep(late)
    got = b""
    while True:
        try:
            part = os.read(fd, 4096)
        except OSError:  # Linux says so at the end
            break
        if not part:
            break
        got += part
    code = ended(pid, 10)
    os.close(fd)
    if code is None:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    return b"the last words" in got, code


def main():
    bad = 0
    for what, argv in (("straight", SAY), ("through tty_shim", [SHIM] + SAY)):
        for late, times in ((0, 200), (0.3, 20), (1.0, 20)):
            res = [words(argv, late) for _ in range(times)]
            lost = sum(not said for said, _ in res)
            codes = sorted({str(c) for _, c in res})
            print(f"{what}, reader {late} s late: words lost {lost} of {times}, exit codes {codes}")
            if argv[0] == SHIM:
                bad += lost + (codes != ["7"])
    # the terminal goes away under a program that talks and one that is quiet
    for what, run in (("quiet", "sleep 60"), ("busy", "while :; do echo talk; done"),
                      ("one that says goodbye", "trap 'echo bye; exit 0' HUP; while :; do sleep 0.1; done")):
        pid, fd = spawn([SHIM, "/bin/sh", "-c", run])
        time.sleep(0.5)
        os.close(fd)
        code = ended(pid, 5)
        print(f"terminal closed under a {what} program: tty_shim", "still runs" if code is None else f"ended ({code})")
        if code is None:
            bad += 1
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
    print("all ok" if not bad else f"{bad} wrong")
    sys.exit(bool(bad))


main()
