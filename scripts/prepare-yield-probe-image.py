#!/usr/bin/env python3
"""Install the static AArch64 syscall probe in a separate regular-file image."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parent.parent


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True, type=Path)
    parser.add_argument("--output", type=Path, default=ROOT / ".build/yield-probe-boot")
    args = parser.parse_args()
    image = args.image.resolve()
    output = args.output.resolve()
    if not image.is_file():
        parser.error("input must be a regular image file")
    tool = ROOT / ".build/host-tools-target/release/redoxfs-image"
    if not tool.is_file():
        parser.error("build redoxfs-image (or run prepare-live-image.py) first")
    output.mkdir(parents=True, exist_ok=True)
    target = output / "redox-yield-probe.img"
    if target == image:
        parser.error("probe output must differ from the input image")
    probe = output / "port-yield-probe"
    obj = output / "port-yield-probe.o"
    subprocess.run(["clang", "--target=aarch64-none-elf", "-c",
                    str(ROOT / "tests/aarch64-yield-probe.S"), "-o", str(obj)],
                   env={**os.environ, "CCACHE_DISABLE": "1"}, check=True)
    subprocess.run(["ld.lld", "-static", "--entry=_start", "--image-base=0x10000",
                    "-Ttext=0x20000", str(obj), "-o", str(probe)], check=True)
    table = json.loads(subprocess.check_output(["sfdisk", "--json", str(image)], text=True))["partitiontable"]
    root = next(part for part in table["partitions"] if part.get("name") == "REDOX")
    offset = str(root["start"] * table["sectorsize"])
    temporary = target.with_suffix(".img.partial")
    shutil.copyfile(image, temporary)
    subprocess.run([str(tool), str(temporary), offset, "create-exec",
                    "/usr/bin/port-yield-probe", str(probe)], check=True)
    verified = output / "verified-probe"
    subprocess.run([str(tool), str(temporary), offset, "get",
                    "/usr/bin/port-yield-probe", str(verified)], check=True)
    if verified.read_bytes() != probe.read_bytes():
        raise SystemExit("probe readback mismatch")
    temporary.replace(target)
    (output / "provenance.json").write_text(json.dumps({
        "base_image": str(image), "base_image_sha256": sha256(image),
        "probe_sha256": sha256(probe), "image_sha256": sha256(target),
        "source_sha256": sha256(ROOT / "tests/aarch64-yield-probe.S"),
        "success": "BRK 0x600d after 1000 yields checking GPRs, SIMD, FPCR, FPSR and a timed NZCV loop",
        "scope": "syscall/register diagnostic; does not verify libc or a usable port",
    }, indent=2) + "\n")
    print(f"Prepared {target}; use test-redox-qemu.py --yield-probe --image {target}")


if __name__ == "__main__":
    main()
