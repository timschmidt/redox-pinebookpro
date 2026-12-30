#!/usr/bin/env python3
"""Stage a checked diagnostic or production image on the inactive eMMC slot over the lab link.

Without --replace-inactive, assemble and verify the transfer locally only.
Requires a logged-in, idle Ion console on the full image. Never reboots.
"""
import argparse
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import secrets
import socket
import stat
import tempfile
import time
import tomllib
import zipfile

from board_image import SECTOR, source_parts, table
from persistent_image import image_tool, redoxfs, sha256
from stage_board import FILES, PRODUCTION_FILES


def build_package(image, directory, *, production=False):
    """Send only the selected root. Leave the GPT, firmware and ESP on the host."""
    _, part = source_parts(table(image), image.stat().st_size)
    offset = part["start"] * SECTOR
    length = part["size"] * SECTOR
    tool = image_tool()
    package = directory / "stage.pyz"
    with zipfile.ZipFile(package, "x", zipfile.ZIP_DEFLATED, compresslevel=1) as archive:
        archive.write(Path(__file__).with_name("stage_board.py"), "__main__.py")
        if production:
            archive.writestr("production", b"")
        for guest in PRODUCTION_FILES if production else FILES:
            local = directory / Path(guest).name
            redoxfs(tool, image, offset, "get", guest, local)
            if not local.stat().st_size:
                raise ValueError(f"Empty {guest}")
            if guest.endswith("redox-slot") and b"staged, boot selection unchanged" not in local.read_bytes():
                raise ValueError("Rebuild the image with redox-slot stage")
            if guest.endswith(".service"):
                service = tomllib.loads(local.read_text()).get("service", {})
                action = "mark-good" if production else "status"
                if service.get("cmd") != "redox-slot" or service.get("args") != [action]:
                    raise ValueError(f"Expected a redox-slot {action} confirmation unit")
            archive.write(local, guest[1:])
        digest = hashlib.sha256()
        with image.open("rb") as src, archive.open("root.img", "w", force_zip64=True) as dst:
            src.seek(offset)
            while length:
                block = src.read(min(length, 1 << 20))
                if not block:
                    raise ValueError("Short read from image")
                dst.write(block)
                digest.update(block)
                length -= len(block)
        archive.writestr("root.sha256", digest.hexdigest())
    with zipfile.ZipFile(package) as archive:
        if archive.testzip() is not None:
            raise ValueError("Transfer archive failed its local readback")
    return package


def check_evidence(image, evidence, *, production=False):
    report = json.loads((evidence / "install.json").read_text())
    trial = json.loads((evidence / "trial/result.json").read_text())
    result = trial.get("verified_slots") or {}
    manual = not production
    if (report.get("status") != "passed" or report.get("update_sha256") != sha256(image)
            or not report.get("stage_first") or result.get("manual_confirmation") is not manual
            or not result.get("trial_confirmed")):
        raise ValueError("Expected a passing --stage-first test with matching confirmation mode")


def command(board, host, port, target, token, size, digest):
    if target not in ("A", "B"):
        raise ValueError("Invalid slot")
    # Both the target and the digest travel over UART. Accept no program
    # or parameters from the network unless all bytes match that digest.
    code = (
        "import hashlib,os,socket,subprocess,sys,tempfile,zipfile;"
        "s=socket.socket();"
        f"s.bind(('{board}',{port}));s.listen(1);s.settimeout(20);"
        "c,a=s.accept();s.close();c.settimeout(30);"
        f"a[0]=='{host}' or sys.exit(1);"
        "d=tempfile.TemporaryDirectory();p=d.name+'/stage.pyz';"
        "f=c.makefile('rb');w=open(p,'xb');"
        f"[w.write(f.read(min(1048576,{size}-i))) for i in range(0,{size},1048576)];"
        "w.close();"
        f"hashlib.file_digest(open(p,'rb'),'sha256').hexdigest()=='{digest}' or sys.exit(1);"
        f"c.sendall(b'{token} VERIFIED'+bytes([10]));"
        # Python 3.12 zipimport cannot launch a ZIP64 application. Extract
        # only the fixed entry point from the verified archive instead.
        "m=zipfile.ZipFile(p).extract('__main__.py',d.name);"
        f"r=subprocess.run(['python3',m,p,'{target}'],capture_output=True);d.cleanup();"
        f"c.sendall(b'{token} '+(r.stdout if not r.returncode else b'FAILED '+r.stderr[-512:]));"
        "c.close()"
    )
    return f'python3 -c "{code}"\r'.encode()


def transfer(package, args):
    port = 20000 + secrets.randbelow(30000)
    token = secrets.token_hex(12)
    target = args.replace_inactive
    line = command(args.board, args.host, port, target, token, package.stat().st_size, sha256(package))
    fd = os.open(args.fifo, os.O_WRONLY | os.O_NONBLOCK)
    try:
        if not stat.S_ISFIFO(os.fstat(fd).st_mode) or len(line) > os.fpathconf(fd, "PC_PIPE_BUF"):
            raise ValueError("Expected a serial daemon FIFO with room for the command")
        if os.write(fd, line) != len(line):
            raise OSError("Incomplete serial command")
    finally:
        os.close(fd)
    deadline = time.monotonic() + 20
    while True:
        time.sleep(1)
        try:
            sock = socket.create_connection((str(args.board), port), timeout=3,
                                            source_address=(str(args.host), 0))
            break
        except (ConnectionRefusedError, TimeoutError):
            if time.monotonic() >= deadline:
                raise TimeoutError("No reply from the serial console")
    with sock, sock.makefile("rb") as stream, package.open("rb") as src:
        sock.settimeout(60)
        # sendfile's timeout covers the entire transfer. Keep a stall
        # timeout for each block even when the full disk takes minutes.
        while chunk := src.read(1 << 20):
            sock.sendall(chunk)
        sock.settimeout(600)
        if stream.readline(128) != f"{token} VERIFIED\n".encode():
            raise ValueError("No verified transfer receipt")
        print("Board verified the archive. Waiting for stage and file readbacks.", flush=True)
        sock.settimeout(1800)
        result = stream.readline(1024)
        if result != f"{token} PBP_STAGED {target} boot selection unchanged\n".encode():
            raise ValueError(f"Stage unconfirmed. Check slot status before retrying. {result!r}")
        print(f"Verified slot {target}. Boot selection unchanged.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True, type=Path, help="a diagnostic --trial-copy or production disk")
    parser.add_argument("--production", action="store_true",
                        help="require a normal auto-confirming image and matching QEMU trial")
    parser.add_argument("--evidence", required=True, type=Path, help="matching QEMU install test output")
    parser.add_argument("--replace-inactive", choices=["A", "B"], help="erase and replace this inactive slot")
    parser.add_argument("--board", type=ipaddress.IPv4Address, default="10.42.0.139")
    parser.add_argument("--host", type=ipaddress.IPv4Address, default="10.42.0.1")
    parser.add_argument("--fifo", type=Path, default=Path.home() / ".cache/pbp-serial/in.fifo")
    args = parser.parse_args()
    try:
        check_evidence(args.image, args.evidence, production=args.production)
        with tempfile.TemporaryDirectory() as tmp:
            package = build_package(args.image, Path(tmp), production=args.production)
            check_evidence(args.image, args.evidence, production=args.production)
            print(f"Checked {package.stat().st_size} bytes for transfer", flush=True)
            if args.replace_inactive:
                transfer(package, args)
    except (ValueError, OSError, KeyError, zipfile.BadZipFile) as e:
        parser.exit(1, f"pbp-stage: {e}\n")


if __name__ == "__main__":
    main()
