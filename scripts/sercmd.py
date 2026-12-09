#!/usr/bin/env python3
"""Send input to the serial daemon and print new output.

  sercmd.py [-t SECS] [--until REGEX] [--raw] [TEXT]
TEXT gets a trailing CR unless --raw. With no TEXT, just waits and prints.
--baud N switches the daemon's baud rate first.
"""
import argparse
import os
import re
import sys
import time

d = os.path.expanduser("~/.cache/pbp-serial")
p = argparse.ArgumentParser()
p.add_argument("text", nargs="?")
p.add_argument("-t", type=float, default=3.0)
p.add_argument("--until")
p.add_argument("--raw", action="store_true")
p.add_argument("--baud", type=int)
p.add_argument("--tail", type=int, default=0, help="also show last N bytes before sending")
a = p.parse_args()
log = d + "/serial.log"
start = os.path.getsize(log)
if a.tail:
    with open(log, "rb") as f:
        f.seek(max(0, start - a.tail))
        sys.stdout.write(f.read().decode("latin1"))
fd = os.open(d + "/in.fifo", os.O_WRONLY)
if a.baud:
    os.write(fd, b"\x00BAUD %d\n" % a.baud)
    time.sleep(0.2)
if a.text is not None:
    t = a.text.encode().decode("unicode_escape").encode("latin1")
    os.write(fd, t if a.raw else t + b"\r")
end = time.time() + a.t
pat = re.compile(a.until.encode()) if a.until else None
pos = start
out = b""
while time.time() < end:
    time.sleep(0.1)
    with open(log, "rb") as f:
        f.seek(pos)
        new = f.read()
    if new:
        pos += len(new)
        out += new
        sys.stdout.write(new.decode("latin1"))
        sys.stdout.flush()
        if pat and pat.search(out):
            break
print()
