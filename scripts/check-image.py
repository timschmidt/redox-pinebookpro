#!/usr/bin/env python3
"""Check staged boot files against a persistent Pinebook image without mounting it."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile

from persistent_image import image_tool, partitions, redoxfs, sha256
from image_packages import RecipeFiles

ROOT = Path(__file__).resolve().parents[1]
TARGET = "aarch64-unknown-redox"
PROFILES = ("minimal", "desktop", "full")

# Paths are relative to both the recipe stage and the installed root.
FILES = {
    "base": [
        "usr/lib/boot/initfs", "usr/bin/redox-slot", "usr/bin/audiod",
        "usr/lib/drivers/xhcid", "usr/lib/drivers/ohcid", "usr/lib/pcid.d/ohcid.toml",
        "usr/lib/drivers/usbhidd", "usr/lib/drivers/usbhubd", "usr/lib/drivers/usbscsid",
        "usr/lib/init.d/20_audiod.service",
        *(f"usr/lib/drivers/rk3399-{driver}" for driver in
          ("audiod", "btd", "dpd", "gpud", "mmcd", "powerd", "spinord", "wifid")),
    ],
    "bootloader": ["usr/lib/boot/bootloader.efi"],
    "brcmfmac43456-firmware": [
        *(f"usr/lib/firmware/brcm/brcmfmac43456-sdio.{ext}" for ext in ("bin", "clm_blob", "txt")),
        "usr/lib/firmware/brcm/BCM4345C5.hcd",
    ],
    "rk3399-dptx-firmware": [
        "usr/lib/firmware/rockchip/dptx.bin",
        "usr/share/licenses/rk3399-dptx-firmware/LICENCE.rockchip",
    ],
    "kernel": ["usr/lib/boot/kernel"],
    "libgcc": ["usr/lib/libgcc_s.so.1"],
    "pkgutils": ["usr/bin/pkg"],
    "redoxfs": ["usr/bin/redoxfs"],
    "relibc": ["usr/lib/libc.so"],
}


def compare(actual, expected, name):
    digest = sha256(actual)
    if digest != sha256(expected):
        raise ValueError(f"{name} differs from staged {expected}")
    return digest


def check(redox, image, offsets, tool, profile):
    paths = dict(FILES)
    if profile in ("desktop", "full"):
        paths["orbutils"] = ["usr/bin/launcher", "usr/bin/wifi-picker", "usr/bin/camera"]
    if profile == "full":
        paths["profiled"] = ["usr/bin/profiled"]
        paths["openssl3"] = ["usr/lib/libcrypto.so.3"]
        paths["clang21"] = ["usr/bin/clang-21"]
        paths["llvm21"] = ["usr/lib/libLLVM.so.21.1"]
        paths["llvm21.runtime"] = ["usr/bin/llvm-ar"]
        paths["lld21"] = ["usr/bin/ld.lld"]
    hashes = {}
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp)
        packaged = RecipeFiles(redox, TARGET, directory)
        packaged.check_initfs()
        target = directory / "installed"
        for recipe, files in paths.items():
            for path in files:
                guest = "/" + path
                redoxfs(tool, image, offsets["REDOX"], "get", guest, target)
                hashes[guest] = compare(target, packaged.file(recipe, path), guest)

        efi = directory / "BOOTAA64.EFI"
        path = "::/EFI/BOOT/BOOTAA64.EFI"
        subprocess.run(["mcopy", "-i", f"{image}@@{offsets['EFI']}", path, efi], check=True)
        hashes[path] = compare(efi, packaged.file("bootloader", "usr/lib/boot/bootloader.efi"), path)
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
        subprocess.run(["cp", "--reflink=auto", "--sparse=always", "--", image, candidate],
                       check=True)
        for kind in (QEMU_PROBES if irq else PROBES):
            binary = build_probe(redox, kind, directory)
            guest = f"/usr/bin/port-check-{kind}"
            redoxfs(tool, candidate, offset, "create-exec", guest, binary)
            copy = directory / "verified"
            redoxfs(tool, candidate, offset, "get", guest, copy)
            compare(copy, binary, guest)
        # Publish the completed copy without replacing an existing path.
        os.link(candidate, output)


def prepare_trial(redox, image, offset, tool, output):
    """Create a diagnostic copy that leaves the fallback selected until mark-good."""
    from runtime_probes import build_report

    output = output.absolute()
    if output.exists() or output.is_symlink():
        raise ValueError("Choose an unused path for the diagnostic trial")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        directory = Path(tmp)
        candidate = directory / "trial.img"
        subprocess.run(["cp", "--reflink=auto", "--sparse=always", "--", image, candidate],
                       check=True)
        binary = build_report(redox, directory)
        service = "/usr/lib/init.d/35_redox-slot-good.service"
        unit = directory / "unit"
        redoxfs(tool, candidate, offset, "get", service, unit)
        original = unit.read_text()
        if original.count('args = ["mark-good"]') != 1 or 'cmd = "redox-slot"' not in original:
            raise ValueError("Unrecognised slot confirmation unit")
        unit.write_text(original[original.index("[unit]"):]
                        .replace("Confirm A/B system slot", "Report A/B system slot for manual confirmation")
                        .replace('args = ["mark-good"]', 'args = ["status"]'))
        for op, guest, src in [("create-exec", "/usr/bin/pbp-report", binary),
                               ("put", service, unit)]:
            redoxfs(tool, candidate, offset, op, guest, src)
            copy = directory / "verified"
            redoxfs(tool, candidate, offset, "get", guest, copy)
            compare(copy, src, guest)
        os.link(candidate, output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--redox", type=Path, default=ROOT / "redox")
    parser.add_argument("--profile", choices=PROFILES, default="minimal")
    parser.add_argument("--image", type=Path, help="defaults to this profile's harddrive.img")
    probe = parser.add_mutually_exclusive_group()
    probe.add_argument("--runtime-copy", type=Path, help="create a diagnostic copy at this new path")
    probe.add_argument("--irq-copy", "--qemu-copy", type=Path,
                       help="create a QEMU-only interrupt, input, fork and suspend inhibitor test copy")
    probe.add_argument("--trial-copy", type=Path,
                       help="add pbp-report to a copy and require manual trial confirmation")
    args = parser.parse_args()
    redox = args.redox.resolve()
    image = args.image or redox / "build/aarch64" / args.profile / "harddrive.img"
    if not image.is_file():
        parser.error("expected a regular disk image")
    table = json.loads(subprocess.check_output(["sfdisk", "--json", image]))["partitiontable"]
    offsets = partitions(table, image.stat().st_size)
    tool = image_tool()
    hashes = check(redox, image, offsets, tool, args.profile)
    if args.runtime_copy:
        prepare_runtime(redox, image, offsets["REDOX"], tool, args.runtime_copy)
    if args.irq_copy:
        prepare_runtime(redox, image, offsets["REDOX"], tool, args.irq_copy, irq=True)
    if args.trial_copy:
        prepare_trial(redox, image, offsets["REDOX"], tool, args.trial_copy)
    print(json.dumps(hashes, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
