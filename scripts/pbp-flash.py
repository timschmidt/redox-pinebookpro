#!/usr/bin/env python3
"""Install a Redox harddrive.img onto the Pinebook Pro eMMC over the network.

The board runs Redox from the SD card and `pbp-recv /scheme/disk.emmc/0`
(tools/pbp-recv). This script:

1. reads the ESP and RedoxFS partitions out of the image's GPT,
2. writes a new GPT for the eMMC that keeps the RK3399 boot loader area
   (sectors 64..65535: idbloader at 64, U-Boot at 16384) untouched:
     p1  EFI    sector 65536, same size as in the image, legacy-bootable
               (U-Boot distro boot scans bootable partitions)
     p2  REDOX  after the ESP up to the end of the disk (1 MiB aligned)
3. sends the partition contents (all-zero chunks are written by the board
   without being transferred),
4. reads everything back on the board and compares SHA-256 hashes.

The RedoxFS keeps the image's size; grow it afterwards on the board with
`redoxfs-resize /scheme/disk.emmc/0p2 max` (after a reboot, so that the
disk driver sees the new partition table).

Usage: pbp-flash.py harddrive.img [--host 10.42.0.139] [--port 9000]
                    [--sectors N] [--dry-run]

`--storage --sectors N` instead prepares a disk (the SD card, with
`pbp-recv /scheme/disk.sdmmc/0`) as storage: a GPT with one partition
"STORAGE" from 1 MiB to the end, whose first MiB is zeroed. Format it on
the board afterwards with `redoxfs-mkfs /scheme/disk.sdmmc/0p0` (after a
reboot, so the driver sees the new table).
"""
import argparse
import hashlib
import json
import os
import socket
import struct
import subprocess
import sys
import tempfile
import time

SECTOR = 512
# Never write here: idbloader (64) and U-Boot (16384) on RK3399.
PROTECTED = range(34, 65536)
ESP_START = 65536
CHUNK = 4 << 20
EMMC_SECTORS = 122142720  # Pinebook Pro 64 GB eMMC (SEC_COUNT)


def image_partitions(image):
    out = subprocess.run(["sfdisk", "--json", image], check=True,
                         capture_output=True, text=True).stdout
    parts = json.loads(out)["partitiontable"]["partitions"]
    esp = next(p for p in parts if p["type"].upper() == "C12A7328-F81F-11D2-BA4B-00A0C93EC93B")
    redox = next(p for p in parts if p.get("name") == "REDOX")
    return esp, redox


def make_storage_gpt(sectors, workdir):
    """Return (head, tail, partition start, partition end)."""
    path = os.path.join(workdir, "storage-gpt.img")
    with open(path, "wb") as f:
        f.truncate(sectors * SECTOR)
    end = ((sectors - 34) // 2048) * 2048 - 1
    subprocess.run(["sgdisk", "-o", "-n", f"1:2048:{end}", "-t", "1:8300",
                    "-c", "1:STORAGE", path], check=True, capture_output=True)
    print(subprocess.run(["sgdisk", "-p", path], check=True, capture_output=True,
                         text=True).stdout)
    with open(path, "rb") as f:
        head = f.read(34 * SECTOR)
        f.seek((sectors - 33) * SECTOR)
        tail = f.read(33 * SECTOR)
    os.unlink(path)
    return head, tail, 2048, end


def make_gpt(sectors, esp_sectors, workdir):
    """Return (head bytes for sectors 0..33, tail bytes for the last 33
    sectors, p2 start, p2 end)."""
    path = os.path.join(workdir, "emmc-gpt.img")
    with open(path, "wb") as f:
        f.truncate(sectors * SECTOR)
    esp_end = ESP_START + esp_sectors - 1
    p2_start = esp_end + 1
    p2_end = ((sectors - 34) // 2048) * 2048 - 1
    subprocess.run([
        "sgdisk", "-o",
        "-n", f"1:{ESP_START}:{esp_end}", "-t", "1:EF00", "-c", "1:EFI",
        "-A", "1:set:2",
        "-n", f"2:{p2_start}:{p2_end}", "-t", "2:8300", "-c", "2:REDOX",
        path,
    ], check=True, capture_output=True)
    print(subprocess.run(["sgdisk", "-p", path], check=True, capture_output=True,
                         text=True).stdout)
    with open(path, "rb") as f:
        head = f.read(34 * SECTOR)
        f.seek((sectors - 33) * SECTOR)
        tail = f.read(33 * SECTOR)
    os.unlink(path)
    return head, tail, p2_start, p2_end


class Source:
    """A byte range of a local file, or literal bytes."""

    def __init__(self, name, dst, data=None, path=None, offset=0, length=None):
        self.name, self.dst, self.data = name, dst, data
        self.path, self.offset = path, offset
        self.length = len(data) if data is not None else length

    def chunks(self):
        if self.data is not None:
            for i in range(0, self.length, CHUNK):
                yield i, self.data[i:i + CHUNK]
            return
        with open(self.path, "rb") as f:
            f.seek(self.offset)
            done = 0
            while done < self.length:
                buf = f.read(min(CHUNK, self.length - done))
                if not buf:
                    raise IOError(f"{self.path}: short read")
                yield done, buf
                done += len(buf)


def check_safe(src, sectors, protect):
    first = src.dst // SECTOR
    last = (src.dst + src.length - 1) // SECTOR
    assert src.dst % SECTOR == 0 and src.length % SECTOR == 0, src.name
    assert last < sectors, f"{src.name} beyond end of disk"
    assert not protect or last < PROTECTED.start or first >= PROTECTED.stop, \
        f"{src.name} ({first}..{last}) overlaps the boot loader area"


def recv_exact(s, n):
    buf = b""
    while len(buf) < n:
        part = s.recv(n - len(buf))
        if not part:
            raise IOError("connection closed")
        buf += part
    return buf


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("image", nargs="?")
    ap.add_argument("--storage", action="store_true")
    ap.add_argument("--host", default="10.42.0.139")
    ap.add_argument("--port", type=int, default=9000)
    ap.add_argument("--sectors", type=int, default=EMMC_SECTORS)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--verify-only", action="store_true")
    args = ap.parse_args()

    if args.storage:
        if args.sectors == EMMC_SECTORS:
            sys.exit("--storage needs --sectors of the target disk (not the eMMC)")
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as wd:
            head, tail, start, _ = make_storage_gpt(args.sectors, wd)
        sources = [
            Source("GPT", 0, data=head),
            Source("backup GPT", (args.sectors - 33) * SECTOR, data=tail),
            Source("partition start", start * SECTOR, data=bytes(1 << 20)),
        ]
    else:
        sources = image_sources(args)
    run(args, sources)


def image_sources(args):
    esp, redox = image_partitions(args.image)
    with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as wd:
        head, tail, p2_start, p2_end = make_gpt(args.sectors, esp["size"], wd)
    if redox["size"] > p2_end - p2_start + 1:
        sys.exit("RedoxFS does not fit")
    return [
        Source("GPT", 0, data=head),
        Source("backup GPT", (args.sectors - 33) * SECTOR, data=tail),
        Source("ESP", ESP_START * SECTOR, path=args.image,
               offset=esp["start"] * SECTOR, length=esp["size"] * SECTOR),
        Source("RedoxFS", p2_start * SECTOR, path=args.image,
               offset=redox["start"] * SECTOR, length=redox["size"] * SECTOR),
    ]


def run(args, sources):
    for src in sources:
        # The boot loader area only exists on the eMMC.
        check_safe(src, args.sectors, protect=not args.storage)
        print(f"{src.name}: {src.length / 2**20:.1f} MiB -> sector {src.dst // SECTOR}")
    if args.dry_run:
        return

    s = socket.create_connection((args.host, args.port), timeout=600)
    s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    hashes = []
    t0 = time.time()
    sent = zeroed = 0
    for src in sources:
        h = hashlib.sha256()
        for off, buf in src.chunks():
            h.update(buf)
            if args.verify_only:
                continue
            if buf.count(0) == len(buf):
                s.sendall(b"Z" + struct.pack("<QQ", src.dst + off, len(buf)))
                zeroed += len(buf)
            else:
                s.sendall(b"W" + struct.pack("<QI", src.dst + off, len(buf)) + buf)
                sent += len(buf)
            dt = time.time() - t0
            print(f"\r{src.name}: {(off + len(buf)) / 2**20:8.1f} / {src.length / 2**20:.1f} MiB"
                  f"  sent {sent / 2**20:.0f} MiB ({sent / 2**20 / max(dt, 1e-3):.1f} MiB/s),"
                  f" zero {zeroed / 2**20:.0f} MiB", end="", flush=True)
        print()
        hashes.append(h.digest())
    if not args.verify_only:
        s.sendall(b"S")
        status = recv_exact(s, 1)[0]
        print(f"sync status {status}")
    ok = True
    for src, digest in zip(sources, hashes):
        s.sendall(b"H" + struct.pack("<QQ", src.dst, src.length))
        remote = recv_exact(s, 32)
        match = remote == digest
        ok &= match
        print(f"verify {src.name}: {'OK' if match else 'MISMATCH'} ({digest.hex()[:16]})")
    s.sendall(b"Q")
    status = recv_exact(s, 1)[0]
    s.close()
    print(f"write status {status}, {time.time() - t0:.0f} s")
    if status != 0 or not ok:
        sys.exit(1)


if __name__ == "__main__":
    main()
