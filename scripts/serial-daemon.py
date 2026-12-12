#!/usr/bin/env python3
"""Persistent serial console logger for the Pinebook Pro.

Appends everything received to LOG and writes anything written to FIFO to the
port. Writing a line "\x00BAUD <rate>\n" to the FIFO changes the baud rate.
Use scripts/sercmd.py to send commands and wait for output.
"""
import argparse
import os
import select
import serial
import time

p = argparse.ArgumentParser()
# The CH340 adapter's ttyUSB number changes when it re-enumerates (e.g. after
# a replug); its by-id link does not.
BY_ID = "/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0"
p.add_argument("--port", default=BY_ID if os.path.exists(BY_ID) else "/dev/ttyUSB0")
p.add_argument("--baud", type=int, default=1500000)
p.add_argument("--log", default=os.path.expanduser("~/.cache/pbp-serial/serial.log"))
p.add_argument("--fifo", default=os.path.expanduser("~/.cache/pbp-serial/in.fifo"))
a = p.parse_args()
os.makedirs(os.path.dirname(a.log), exist_ok=True)
if not os.path.exists(a.fifo):
    os.mkfifo(a.fifo)
with open(os.path.dirname(a.log) + "/daemon.pid", "w") as f:
    f.write(str(os.getpid()))
s = serial.Serial(a.port, a.baud, timeout=0)
log = open(a.log, "ab", buffering=0)
fd = os.open(a.fifo, os.O_RDWR | os.O_NONBLOCK)
with open(os.path.dirname(a.log) + "/baud", "w") as f:
    f.write(str(a.baud))
pending = b""
while True:
    r, _, _ = select.select([s.fileno(), fd], [], [], 1.0)
    if s.fileno() in r:
        try:
            d = s.read(65536)
        except serial.SerialException:
            time.sleep(1)
            continue
        if d:
            log.write(d)
    if fd in r:
        pending += os.read(fd, 65536)
        while pending:
            if pending.startswith(b"\x00BAUD "):
                if b"\n" not in pending:
                    break
                line, pending = pending.split(b"\n", 1)
                s.baudrate = int(line.split()[1])
                with open(os.path.dirname(a.log) + "/baud", "w") as f:
                    f.write(str(s.baudrate))
                log.write(b"\n[serial-daemon: baud %d]\n" % s.baudrate)
                continue
            idx = pending.find(b"\x00")
            chunk, pending = (pending, b"") if idx < 0 else (pending[:idx], pending[idx:])
            if not chunk:
                break
            # Pace writes: the DW UART FIFO and slow consoles can drop input.
            for i in range(0, len(chunk), 16):
                s.write(chunk[i:i + 16])
                s.flush()
                time.sleep(0.004)
