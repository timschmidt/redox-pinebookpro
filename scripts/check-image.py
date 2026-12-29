#!/usr/bin/env python3
"""Check staged boot files against a persistent Pinebook image without mounting it."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
TARGET = "aarch64-unknown-redox"
PROFILES = ("minimal", "desktop", "full")

# Paths are relative to both the recipe stage and the installed root.
FILES = {
    "base": [
        "usr/lib/boot/initfs", "usr/bin/redox-slot", "usr/bin/audiod",
        "usr/lib/init.d/20_audiod.service",
        *(f"usr/lib/drivers/rk3399-{driver}" for driver in
          ("audiod", "btd", "gpud", "mmcd", "powerd", "spinord", "wifid")),
    ],
    "bootloader": ["usr/lib/boot/bootloader.efi"],
    "kernel": ["usr/lib/boot/kernel"],
    "pkgutils": ["usr/bin/pkg"],
    "redoxfs": ["usr/bin/redoxfs"],
    "relibc": ["usr/lib/libc.so"],
}


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def partitions(table, length):
    """Validate the two partitions we use before invoking either reader."""
    if table["label"] != "gpt" or table["unit"] != "sectors":
        raise ValueError("Expected a GPT with sector offsets")
    sector = table["sectorsize"]
    if sector not in (512, 4096):
        raise ValueError("Unexpected sector size")
    offsets = {}
    end = 0
    for part in sorted(table["partitions"], key=lambda p: p["start"]):
        start = sector * part["start"]
        size = sector * part["size"]
        if start <= 0 or size <= 0 or start < end or start + size > length:
            raise ValueError("Overlapping or out-of-range partitions")
        end = start + size
        name = part.get("name")
        if name in ("EFI", "REDOX"):
            if name in offsets:
                raise ValueError(f"Duplicate {name} partition")
            offsets[name] = start
    if offsets.keys() != {"EFI", "REDOX"}:
        raise ValueError("Expected EFI and REDOX partitions")
    return offsets


def image_tool():
    target = ROOT / ".build/host-tools-target"
    subprocess.run(["cargo", "build", "--locked", "--release", "--quiet", "--target-dir", target,
                    "--manifest-path", ROOT / "tools/redoxfs-image/Cargo.toml"], check=True)
    return target / "release/redoxfs-image"


def redoxfs(tool, image, offset, op, guest, local):
    subprocess.run([tool, image, str(offset), op, guest, local], check=True,
                   stdout=subprocess.DEVNULL)


def compare(actual, expected, name):
    digest = sha256(actual)
    if digest != sha256(expected):
        raise ValueError(f"{name} differs from staged {expected}")
    return digest


def check(redox, image, offsets, tool, full=False):
    recipes = redox / "recipes/core"
    paths = dict(FILES)
    if full:
        paths["profiled"] = ["usr/bin/profiled"]
    hashes = {}
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp)
        target = directory / "installed"
        for recipe, files in paths.items():
            stage = recipes / recipe / "target" / TARGET / "stage"
            for path in files:
                guest = "/" + path
                redoxfs(tool, image, offsets["REDOX"], "get", guest, target)
                hashes[guest] = compare(target, stage / path, guest)

        efi = directory / "BOOTAA64.EFI"
        path = "::/EFI/BOOT/BOOTAA64.EFI"
        subprocess.run(["mcopy", "-i", f"{image}@@{offsets['EFI']}", path, efi], check=True)
        hashes[path] = compare(efi, recipes / "bootloader/target" / TARGET /
                               "stage/usr/lib/boot/bootloader.efi", path)
    return hashes


def prepare_runtime(redox, image, offset, tool, output, *, irq=False):
    """Add the selected checks to a separate image and read each back."""
    output = output.absolute()
    if output.exists() or output.is_symlink() or output.resolve() == image.resolve():
        raise ValueError("Choose an unused regular-file path for the probe image")
    output.parent.mkdir(parents=True, exist_ok=True)
    from runtime_probes import PROBES, QEMU_PROBES, build_probe

    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        directory = Path(tmp)
        candidate = directory / "probe.img"
        shutil.copyfile(image, candidate)
        for kind in (QEMU_PROBES if irq else PROBES):
            binary = build_probe(redox, kind, directory)
            guest = f"/usr/bin/port-check-{kind}"
            redoxfs(tool, candidate, offset, "create-exec", guest, binary)
            copy = directory / "verified"
            redoxfs(tool, candidate, offset, "get", guest, copy)
            compare(copy, binary, guest)
        # Publish the completed copy without replacing an existing path.
        os.link(candidate, output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--redox", type=Path, default=ROOT / "redox")
    parser.add_argument("--profile", choices=PROFILES, default="minimal")
    parser.add_argument("--image", type=Path, help="defaults to this profile's harddrive.img")
    probe = parser.add_mutually_exclusive_group()
    probe.add_argument("--runtime-copy", type=Path, help="create a diagnostic copy at this new path")
    probe.add_argument("--irq-copy", type=Path, help="create a QEMU-only interrupt test copy")
    args = parser.parse_args()
    redox = args.redox.resolve()
    image = args.image or redox / "build/aarch64" / args.profile / "harddrive.img"
    if not image.is_file():
        parser.error("expected a regular disk image")
    table = json.loads(subprocess.check_output(["sfdisk", "--json", image]))["partitiontable"]
    offsets = partitions(table, image.stat().st_size)
    tool = image_tool()
    hashes = check(redox, image, offsets, tool, args.profile == "full")
    if args.runtime_copy:
        prepare_runtime(redox, image, offsets["REDOX"], tool, args.runtime_copy)
    if args.irq_copy:
        prepare_runtime(redox, image, offsets["REDOX"], tool, args.irq_copy, irq=True)
    print(json.dumps(hashes, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
