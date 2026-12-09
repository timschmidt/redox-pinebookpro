#!/usr/bin/env python3
"""Send a file to U-Boot's `loady ADDR` over the Pinebook Pro serial console.

Pauses scripts/serial-daemon.py (if running) while sz owns the port, then
restarts it. U-Boot must be at its prompt. Prints the measured rate.
"""
import argparse
import os
import signal
import subprocess
import sys
import time

import serial

HERE = os.path.dirname(os.path.abspath(__file__))
STATE = os.path.expanduser("~/.cache/pbp-serial")


def daemon_pids():
    out = subprocess.run(["pgrep", "-f", "serial-daemon.py"], capture_output=True, text=True).stdout
    return [int(p) for p in out.split()]


def main():
    p = argparse.ArgumentParser()
    p.add_argument("file")
    p.add_argument("--addr", default="0x10000000")
    p.add_argument("--port", default="/dev/ttyUSB0")
    a = p.parse_args()
    baud = int(open(STATE + "/baud").read()) if os.path.exists(STATE + "/baud") else 1500000
    pids = daemon_pids()
    for pid in pids:
        os.kill(pid, signal.SIGTERM)
    time.sleep(0.5)
    log = open(STATE + "/serial.log", "ab", buffering=0)
    rc = 1
    try:
        s = serial.Serial(a.port, baud, timeout=0.2)
        s.reset_input_buffer()
        s.write(b"loady %s\r" % a.addr.encode())
        buf = b""
        end = time.time() + 10
        while time.time() < end and b"C" not in buf.split(b"\n")[-1]:
            buf += s.read(256)
        log.write(buf)
        s.close()
        size = os.path.getsize(a.file)
        t = time.time()
        with open(a.port, "r+b", buffering=0) as tty:
            subprocess.run(["stty", "-F", a.port, str(baud), "raw", "-echo", "-crtscts"], check=True)
            rc = subprocess.run(["sz", "--ymodem", "-k", "-b", a.file], stdin=tty, stdout=tty).returncode
        dt = time.time() - t
        print(f"sz rc={rc} {size} bytes in {dt:.1f}s = {size / dt / 1024:.1f} KiB/s", file=sys.stderr)
        s = serial.Serial(a.port, baud, timeout=0.5)
        s.write(b"\r")
        time.sleep(1)
        out = s.read(4096)
        log.write(out)
        sys.stdout.write(out.decode("latin1"))
        s.close()
    finally:
        if pids:
            subprocess.Popen([sys.executable, HERE + "/serial-daemon.py", "--baud", str(baud)],
                             stdout=open(os.path.expanduser("~/.cache/pbp-serial-daemon.out"), "a"),
                             stderr=subprocess.STDOUT, start_new_session=True)
    return rc


if __name__ == "__main__":
    sys.exit(main())
