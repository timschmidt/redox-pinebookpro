"""On-board half of pbp-stage.py. This script only stages, never selects a root."""
import hashlib
from pathlib import Path
import subprocess
import sys
import zipfile

DISK = "/scheme/disk.emmc/0"
PRODUCTION_FILES = ("/usr/bin/redox-slot", "/usr/lib/boot/kernel",
                    "/usr/lib/boot/initfs", "/usr/lib/init.d/35_redox-slot-good.service")
FILES = (*PRODUCTION_FILES, "/usr/bin/pbp-report")


def check_target(status, target):
    if target not in ("A", "B"):
        raise ValueError("Name the inactive slot explicitly")
    running = "B" if target == "A" else "A"
    expected = [f"disk: {DISK}", f"running: slot {running}", f"default: slot {running}"]
    lines = [s for s in status.splitlines() if s.startswith(("disk:", "running:", "default:", "next boot:"))]
    if lines != expected:
        raise ValueError("Expected a normal boot of the opposite eMMC slot and no pending trial")


def unpack(source, output, length, digest):
    # Preserve the empty tail of the partition as a hole. Do not need
    # another GiB of writes to unpack a small desktop filesystem.
    zero = bytes(1 << 20)
    total = 0
    with output.open("xb") as stream:
        while chunk := source.read(len(zero)):
            if chunk == zero:
                stream.seek(len(chunk), 1)
            else:
                stream.write(chunk)
            total += len(chunk)
        stream.truncate(total)
    with output.open("rb") as stream:
        if total != length or hashlib.file_digest(stream, "sha256").hexdigest() != digest:
            raise ValueError("Unpacked root failed readback")


def stage(package, target):
    directory = package.parent
    binary = directory / "redox-slot"
    root = directory / "root.img"

    def run(*args):
        proc = subprocess.run([str(binary), "--disk", DISK, *args], capture_output=True)
        if proc.returncode:
            # Do not send arbitrary user paths or file contents over the test link.
            raise RuntimeError(f"redox-slot {args[0]} failed ({proc.returncode})")
        return proc.stdout.decode()

    with zipfile.ZipFile(package) as archive:
        files = PRODUCTION_FILES if "production" in archive.namelist() else FILES
        for guest in files:
            with (directory / Path(guest).name).open("xb") as stream:
                stream.write(archive.read(guest[1:]))
        binary.chmod(0o700)
        check_target(run("status"), target)
        with archive.open("root.img") as src:
            unpack(src, root, archive.getinfo("root.img").file_size,
                   archive.read("root.sha256").decode())
    check_target(run("status"), target)
    receipt = run("stage", str(root))
    if f"slot {target} staged, boot selection unchanged" not in receipt:
        raise ValueError("Missing staging receipt")
    for guest in files:
        run("compare", target, str(directory / Path(guest).name), guest)
    wifi = "/etc/net/wifi.conf"
    run("compare", target, wifi, wifi)
    check_target(run("status"), target)
    print(f"PBP_STAGED {target} boot selection unchanged")


if __name__ == "__main__":
    stage(Path(sys.argv[1]).resolve(), sys.argv[2])
