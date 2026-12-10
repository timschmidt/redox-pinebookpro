#!/usr/bin/env python3
"""Install files onto the Pinebook Pro's EFI partition from U-Boot.

  pbp-esp-install.py LOCAL:ESP_PATH [LOCAL:ESP_PATH ...] [--boot] [--rm ESP_PATH]
                     [--dev "mmc 0:1"]

The default target is the eMMC install's ESP (mmc 0:1). A bootable Redox SD
card's ESP is "mmc 1:2".

U-Boot must be at its prompt (scripts/pbp-uboot.py). Each file is gzip'd,
sent with pbp-send.py, unzipped in RAM, written with fatwrite, read back and
crc-checked. --boot runs U-Boot's `boot` afterwards.
"""
import argparse
import gzip
import os
import re
import subprocess
import sys
import tempfile
import time
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
D = os.path.expanduser("~/.cache/pbp-serial")
LOG = D + "/serial.log"
DEV = "mmc 0:1"
GZ_ADDR = 0x30000000
RAM_ADDR = 0x10000000


def cmd(text, until=rb"=> $", timeout=30):
    start = os.path.getsize(LOG)
    fd = os.open(D + "/in.fifo", os.O_WRONLY)
    os.write(fd, text.encode() + b"\r")
    os.close(fd)
    end = time.time() + timeout
    rx = re.compile(until, re.M)
    while time.time() < end:
        time.sleep(0.1)
        with open(LOG, "rb") as f:
            f.seek(start)
            out = f.read()
        if rx.search(out.replace(b"\r", b"")):
            return out.decode("latin1")
    raise TimeoutError(f"{text!r}: {out[-300:]!r}")


def install(local, esp_path):
    data = open(local, "rb").read()
    with tempfile.NamedTemporaryFile(suffix=".gz", delete=False) as t:
        t.write(gzip.compress(data, 9))
        gz = t.name
    try:
        r = subprocess.run([sys.executable, HERE + "/pbp-send.py", gz, "--dest", hex(GZ_ADDR)])
        if r.returncode:
            raise RuntimeError("transfer failed")
    finally:
        os.unlink(gz)
    cmd(f"unzip {GZ_ADDR:x} {RAM_ADDR:x}")
    d = os.path.dirname(esp_path.replace("\\", "/"))
    if d:
        cmd(f"fatmkdir {DEV} {d}")
    out = cmd(f"fatwrite {DEV} {RAM_ADDR:x} {esp_path} {len(data):x}")
    if "bytes written" not in out:
        raise RuntimeError(out)
    cmd(f"mw.b {RAM_ADDR:x} 0 {len(data):x}")
    cmd(f"fatload {DEV} {RAM_ADDR:x} {esp_path}")
    out = cmd(f"crc32 {RAM_ADDR:x} {len(data):x}")
    got = re.search(r"==> ([0-9a-f]{8})", out).group(1)
    want = "%08x" % zlib.crc32(data)
    if got != want:
        raise RuntimeError(f"{esp_path}: readback crc {got} != {want}")
    print(f"installed {local} -> {esp_path} ({len(data)} bytes, crc {got})")


def main():
    global DEV
    ap = argparse.ArgumentParser()
    ap.add_argument("pairs", nargs="*")
    ap.add_argument("--rm", action="append", default=[])
    ap.add_argument("--boot", action="store_true")
    ap.add_argument("--dev", default=DEV, help="U-Boot device:partition of the ESP")
    a = ap.parse_args()
    DEV = a.dev
    cmd("")
    for p in a.rm:
        cmd(f"fatrm {DEV} {p}")
        print(f"removed {p}")
    for pair in a.pairs:
        local, esp = pair.split(":", 1)
        install(local, esp)
    if a.boot:
        fd = os.open(D + "/in.fifo", os.O_WRONLY)
        os.write(fd, b"boot\r")
        os.close(fd)
        print("booting")
    return 0


if __name__ == "__main__":
    sys.exit(main())
