#!/usr/bin/env python3
"""Fast raw transfer of a file into Pinebook Pro RAM from the U-Boot prompt.

Steps: ensure tools/uart-rx/uart-rx.bin is at RX_ADDR (loaded once per boot
via ymodem, verified by crc32), run `go RX_ADDR DEST`, stream the payload,
and verify with U-Boot's crc32. Pauses scripts/serial-daemon.py meanwhile.
Prints "OK <len>" on success. Exit status nonzero on failure.
"""
import argparse
import os
import re
import signal
import subprocess
import sys
import time
import zlib

import serial

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
STATE = os.path.expanduser("~/.cache/pbp-serial")
RX_BIN = os.path.join(ROOT, "tools/uart-rx/uart-rx.bin")
RX_ADDR = 0x00280000


def daemon_pids():
    out = subprocess.run(["pgrep", "-f", "serial-daemon.py"], capture_output=True, text=True).stdout
    return [int(p) for p in out.split() if int(p) != os.getpid()]


class Port:
    def __init__(self, dev, baud, log):
        self.s = serial.Serial(dev, baud, timeout=0.05)
        self.log = log
        self.buf = b""

    def read_until(self, pat, timeout):
        rx = re.compile(pat)
        end = time.time() + timeout
        while True:
            m = rx.search(self.buf)
            if m:
                self.buf = self.buf[m.end():]
                return m
            if time.time() > end:
                break
            d = self.s.read(4096)
            if d:
                self.log.write(d)
                self.buf += d
        raise TimeoutError(f"waiting for {pat!r}; got {self.buf[-300:]!r}")

    def cmd(self, text, pat=rb"=> ", timeout=10):
        self.buf = b""
        self.s.write(text.encode() + b"\r")
        return self.read_until(pat, timeout)


def ensure_receiver(p, dev, baud):
    data = open(RX_BIN, "rb").read()
    want = "%08x" % zlib.crc32(data)
    m = p.cmd("crc32 %x %x" % (RX_ADDR, len(data)), rb"==> ([0-9a-f]{8})")
    p.read_until(rb"=> ", 5)
    if m.group(1).decode() == want:
        return
    p.s.close()
    rc = subprocess.run([sys.executable, HERE + "/pbp-loady.py", RX_BIN, "--addr", hex(RX_ADDR)],
                        capture_output=True).returncode
    p.s.open()
    if rc != 0:
        raise RuntimeError("ymodem load of receiver failed")
    m = p.cmd("crc32 %x %x" % (RX_ADDR, len(data)), rb"==> ([0-9a-f]{8})")
    p.read_until(rb"=> ", 5)
    if m.group(1).decode() != want:
        raise RuntimeError("receiver crc mismatch after load")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("file")
    ap.add_argument("--dest", default="0x20000000")
    ap.add_argument("--port", default="/dev/ttyUSB0")
    ap.add_argument("--chunk", type=int, default=4096)
    a = ap.parse_args()
    baud = int(open(STATE + "/baud").read()) if os.path.exists(STATE + "/baud") else 1500000
    pids = daemon_pids()
    for pid in pids:
        os.kill(pid, signal.SIGTERM)
    time.sleep(0.3)
    log = open(STATE + "/serial.log", "ab", buffering=0)
    data = open(a.file, "rb").read()
    dest = int(a.dest, 16)
    ok = False
    try:
        p = Port(a.port, baud, log)
        p.cmd("")
        ensure_receiver(p, a.port, baud)
        p.buf = b""
        p.s.write(b"go %x %x\r" % (RX_ADDR, dest))
        p.read_until(rb"RDY\n", 10)
        t = time.time()
        p.s.write(b"PBPX" + len(data).to_bytes(4, "little"))
        for i in range(0, len(data), a.chunk):
            p.s.write(data[i:i + a.chunk])
        p.s.flush()
        p.read_until(rb"rc = 0x[0-9a-f]+", 30 + len(data) / 100000)
        dt = time.time() - t
        p.read_until(rb"=> ", 5)
        m = p.cmd("crc32 %x %x" % (dest, len(data)), rb"==> ([0-9a-f]{8})")
        p.read_until(rb"=> ", 5)
        got, want = m.group(1).decode(), "%08x" % zlib.crc32(data)
        print(f"{len(data)} bytes in {dt:.1f}s = {len(data) / dt / 1024:.1f} KiB/s crc {got} want {want}",
              file=sys.stderr)
        ok = got == want
        print(("OK %d" if ok else "BAD %d") % len(data))
    finally:
        if pids:
            subprocess.Popen([sys.executable, HERE + "/serial-daemon.py", "--baud", str(baud)],
                             stdout=open(os.path.expanduser("~/.cache/pbp-serial-daemon.out"), "a"),
                             stderr=subprocess.STDOUT, start_new_session=True)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
