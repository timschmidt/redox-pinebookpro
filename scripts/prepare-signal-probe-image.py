#!/usr/bin/env python3
"""Add a real libc signal/TLS diagnostic to a separate live image."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parent.parent


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    image = args.image.resolve()
    output = args.output.resolve()
    target = output / "redox-signal-probe.img"
    if not image.is_file() or image == target:
        parser.error("input must be a regular file distinct from the output image")
    runtime = ROOT / ".build/relibc-build"
    crt = ROOT / ".build/relibc-target/aarch64-unknown-redox/release"
    tool = ROOT / ".build/host-tools-target/release/redoxfs-image"
    output.mkdir(parents=True, exist_ok=True)
    objects = []
    environment = {**os.environ, "CCACHE_DISABLE": "1"}
    for suffix in ("c", "S"):
        source = ROOT / f"tests/aarch64-signal-probe.{suffix}"
        obj = output / f"signal-{suffix}.o"
        subprocess.run(["clang", "--target=aarch64-none-elf", "-ffixed-x18", "-O2", "-fPIE",
                        "-fno-stack-protector", "-nostdinc", "-c", str(source), "-o", str(obj)],
                       env=environment, check=True)
        objects.append(str(obj))
    probe = output / "port-signal-probe"
    subprocess.run(["ld.lld", "-pie", "--entry=_start", "--dynamic-linker=/lib/ld.so.1",
                    "-z", "max-page-size=0x1000", str(crt / "crt0.o"), str(crt / "crti.o"),
                    *objects, str(runtime / "libc.so"), str(crt / "crtn.o"), "-o", str(probe)], check=True)
    table = json.loads(subprocess.check_output(["sfdisk", "--json", str(image)], text=True))["partitiontable"]
    partition = next(p for p in table["partitions"] if p.get("name") == "REDOX")
    offset = str(partition["start"] * table["sectorsize"])
    temporary = target.with_suffix(".img.partial")
    shutil.copyfile(image, temporary)
    subprocess.run([str(tool), str(temporary), offset, "create-exec", "/usr/bin/port-signal-probe", str(probe)], check=True)
    verified = output / "verified-probe"
    subprocess.run([str(tool), str(temporary), offset, "get", "/usr/bin/port-signal-probe", str(verified)], check=True)
    if sha(verified) != sha(probe):
        raise SystemExit("signal probe readback differs")
    temporary.replace(target)
    (output / "provenance.json").write_text(json.dumps({
        "base_image": str(image), "base_image_sha256": sha(image),
        "image_sha256": sha(target), "probe_sha256": sha(probe),
        "source_sha256": {suffix: sha(ROOT / f"tests/aarch64-signal-probe.{suffix}") for suffix in ("c", "S")},
        "scope": "100 real thread-directed SIGUSR1 deliveries; x1..x8, x9, NZCV, stack canary, per-thread initialized TLS",
        "success_marker": "PBP_SIGNAL_REGS_OK",
    }, indent=2) + "\n")
    print(f"Prepared {target}")


if __name__ == "__main__":
    main()
