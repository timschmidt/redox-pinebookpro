#!/usr/bin/env python3
"""Send a file to U-Boot's `loady ADDR` over the Pinebook Pro serial console.

Pauses scripts/serial-daemon.py (if running) while sz owns the port, then
restarts it. U-Boot must be at its prompt. Prints the measured rate.
"""
import argparse
import os
import subprocess
import sys
import time

import serial

import board_serial

HERE = os.path.dirname(os.path.abspath(__file__))
STATE = os.path.expanduser("~/.cache/pbp-serial")


def receiver_ready(data):
    last = data.rsplit(b"\n", 1)[-1].strip()
    return bool(last) and not last.strip(b"C")


def main():
    p = argparse.ArgumentParser()
    p.add_argument("file")
    p.add_argument("--addr", default="0x10000000")
    p.add_argument("--port", default=board_serial.port())
    a = p.parse_args()
    baud = int(board_serial.saved("baud", "1500000"))
    size = os.path.getsize(a.file)
    log = open(STATE + "/serial.log", "ab", buffering=0)
    rc = 1
    s = None
    board_serial.stop()
    try:
        s = serial.Serial(a.port, baud, timeout=0.2)
        s.reset_input_buffer()
        s.write(b"loady %s\r" % a.addr.encode())
        buf = b""
        end = time.monotonic() + 10
        while time.monotonic() < end and not receiver_ready(buf):
            buf += s.read(256)
        log.write(buf)
        s.close()
        if not receiver_ready(buf):
            raise TimeoutError("No YMODEM request from U-Boot. Check the serial return path.")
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
        if s is not None:
            s.close()
        log.close()
        if not os.environ.get("PBP_NO_RESTART"):
            subprocess.run([HERE + "/serial-daemon-restart.sh", str(baud), "--port", a.port],
                           stdout=subprocess.DEVNULL, check=True)
    return rc


if __name__ == "__main__":
    sys.exit(main())
