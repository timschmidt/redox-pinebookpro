#!/usr/bin/env python3
"""Bring the Pinebook Pro to an interactive U-Boot prompt from any state.

Handles: U-Boot prompt, Redox login prompt, Redox shell, or a board that is
rebooting/booting (catches "Hit any key"). Uses the serial daemon FIFO/log.
Afterwards sets U-Boot stdout/stderr to serial only (not saved) so input is
not dropped while the slow video console renders.
"""
import os
import re
import sys
import time

D = os.path.expanduser("~/.cache/pbp-serial")
LOG = D + "/serial.log"
ANSI = re.compile(rb"\x1b\[[0-9;?]*[a-zA-Z]|\x1b\][^\x07]*\x07")


def send(b):
    fd = os.open(D + "/in.fifo", os.O_WRONLY)
    os.write(fd, b)
    os.close(fd)


def wait(pattern, timeout, start=None):
    pos = os.path.getsize(LOG) if start is None else start
    rx = re.compile(pattern)
    end = time.time() + timeout
    buf = b""
    while time.time() < end:
        time.sleep(0.1)
        with open(LOG, "rb") as f:
            f.seek(pos)
            new = f.read()
        if new:
            pos += len(new)
            buf += new
            m = rx.search(ANSI.sub(b"", buf))
            if m:
                return m
    return None


def main():
    timeout = float(sys.argv[1]) if len(sys.argv) > 1 else 240
    deadline = time.time() + timeout
    start = os.path.getsize(LOG)
    if "--wait-power-on" in sys.argv:
        print("waiting for power-on", flush=True)
        if not wait(rb"Hit any key", timeout, start):
            print("never saw U-Boot autoboot prompt", file=sys.stderr)
            return 1
        state = b"Hit"
        return finish()
    send(b"\r")
    m = wait(rb"(=> $|login: ?$|# ?$|\$ ?$|Hit any key)", 3, start)
    state = m.group(1) if m else b""
    if state.startswith(b"=>"):
        pass
    elif state.startswith(b"Hit"):
        pass
    else:
        # Kernel serial magic key: three Ctrl-\\ force a PSCI reset. If the
        # kernel is wedged, the hardware watchdog resets the board instead.
        start = os.path.getsize(LOG)
        for _ in range(3):
            send(b"\x1c")
            time.sleep(0.2)
        if not wait(rb"Hit any key", max(1, deadline - time.time()), start):
            print("never saw U-Boot autoboot prompt", file=sys.stderr)
            return 1
    return finish()


def finish():
    for _ in range(30):
        send(b" ")
        time.sleep(0.05)
    send(b"\r")
    if not wait(rb"=> $", 5):
        print("no U-Boot prompt", file=sys.stderr)
        return 1
    for cmd in (b"setenv stdout serial\r", b"setenv stderr serial\r"):
        send(cmd)
        time.sleep(0.3)
    print("U-Boot prompt ready")
    return 0


if __name__ == "__main__":
    sys.exit(main())
