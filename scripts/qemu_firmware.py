#!/usr/bin/env python3
"""Build a checked QEMU virt boot ROM with TF-A EL3 and kernel-mode EDK2.

For the virtual machine only. The Pinebook Pro uses board_firmware.py.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

from board_firmware import DTC_REVISION, REVISION, ROOT, export, tfa_sources

RPM = "edk2-aarch64-20260812-6.fc43.noarch.rpm"
URL = "https://dl.fedoraproject.org/pub/fedora/linux/updates/43/Everything/x86_64/Packages/e/" + RPM
RPM_SIZE = 11308748
RPM_SHA = "283a3092e26551ff685c8a7c968a8028fb832dd39bad00a40e8a4c6760adc7d1"
EFI = "QEMU_EFI.kernel.fd"
EFI_SIZE = 3145728
EFI_SHA = "50666c3bf58ed85110e72e2be296cbbbf17ac76a7c82fc88c4907f75e391b9cc"
FIP_OFFSET = 64 * 4096
ROM_SHA = "f4a76c6ce5d50766f7408f405af06c1c5d2933d1b46066e6ac04b7628d991c68"


def verify(path, size, digest):
    if path.stat().st_size != size or hashlib.sha256(path.read_bytes()).hexdigest() != digest:
        raise ValueError(f"Unexpected size or digest for {path.name}")


def edk2(cache, offline):
    firmware = cache / EFI
    if not firmware.exists():
        rpm = cache / RPM
        if not rpm.exists():
            if offline:
                raise ValueError(f"Missing {EFI} or {RPM} in {cache}")
            with tempfile.NamedTemporaryFile(dir=cache) as tmp:
                subprocess.run(["curl", "--proto", "=https", "--fail", "--silent", "--show-error",
                                "--location", "--retry", "3", "--max-filesize", str(RPM_SIZE),
                                "--output", tmp.name, URL], check=True)
                verify(Path(tmp.name), RPM_SIZE, RPM_SHA)
                os.link(tmp.name, rpm)
        verify(rpm, RPM_SIZE, RPM_SHA)
        with tempfile.NamedTemporaryFile(dir=cache) as tmp:
            subprocess.run(["bsdtar", "-xOf", rpm, "./usr/share/edk2/aarch64/" + EFI],
                           stdout=tmp, check=True)
            verify(Path(tmp.name), EFI_SIZE, EFI_SHA)
            os.link(tmp.name, firmware)
    verify(firmware, EFI_SIZE, EFI_SHA)
    return firmware


def flash(boot, fip):
    if not 0 < len(boot) <= FIP_OFFSET or not fip:
        raise ValueError("Invalid QEMU BL1 or FIP size")
    return boot.ljust(FIP_OFFSET, b"\0") + fip


def build(args):
    dest = args.output.resolve()
    if dest.exists() or args.output.is_symlink():
        raise ValueError(f"Output path already exists: {args.output}")
    cache = args.cache.resolve()
    if any(not re.fullmatch(r"[/a-zA-Z0-9_.-]+", str(p)) for p in (dest, cache)):
        raise ValueError("Use simple build and cache paths without spaces or shell metacharacters")
    env = os.environ.copy()
    env["CCACHE_DISABLE"] = "1"
    env["PATH"] = str(args.redox.resolve() / "prefix/aarch64-unknown-redox/sysroot/bin") + os.pathsep + env["PATH"]
    for tool in ("aarch64-unknown-redox-gcc", "make", "git", "tar", "dtc", "cc"):
        if not shutil.which(tool, path=env["PATH"]):
            raise ValueError(f"Missing build tool {tool}")
    cache.mkdir(parents=True, exist_ok=True)
    firmware = edk2(cache, args.offline)
    source, dtc = tfa_sources(cache, args.offline)
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
        work = Path(tmp)
        tree = work / "tf-a"
        export(source, REVISION, tree)
        export(dtc, DTC_REVISION, tree / "contrib/dtc")
        subprocess.run(["make", "-C", tree, "-j6", f"BUILD_BASE={work / 'build'}",
                        "PLAT=qemu", "QEMU_USE_GIC_DRIVER=QEMU_GICV3",
                        "CROSS_COMPILE=aarch64-unknown-redox-", "BUILD_STRING=v2.16.0",
                        'BUILD_MESSAGE_TIMESTAMP="09:22:44, Dec 12 2026"',
                        f"BL33={firmware}", "all", "fip"], check=True, env=env)
        release = work / "build/qemu/release"
        rom = flash((release / "bl1.bin").read_bytes(), (release / "fip.bin").read_bytes())
        digest = hashlib.sha256(rom).hexdigest()
        if digest != ROM_SHA:
            raise ValueError(f"Unexpected QEMU ROM digest {digest}, expected {ROM_SHA}")
        out = work / "out"
        out.mkdir()
        (out / "flash.bin").write_bytes(rom)
        manifest = dict(machine="virt,secure=on,gic-version=3,virtualization=on,acpi=off",
                        tfa=REVISION, dtc=DTC_REVISION, fip_offset=FIP_OFFSET, rpm=URL,
                        rpm_sha256=RPM_SHA, bl33_sha256=EFI_SHA, sha256=digest)
        (out / "firmware.json").write_text(json.dumps(manifest, indent=2) + "\n")
        dest.mkdir(mode=0o700)
        for file in out.iterdir():
            os.link(file, dest / file.name)
    print(f"Verified QEMU virt ROM in {dest}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True, help="new directory for QEMU firmware")
    parser.add_argument("--redox", type=Path, default=ROOT / "redox", help="Redox checkout with cross GCC")
    parser.add_argument("--cache", type=Path, default=ROOT / ".build/firmware-inputs")
    parser.add_argument("--offline", action="store_true", help="require all inputs in the local cache")
    args = parser.parse_args()
    try:
        build(args)
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f"qemu_firmware: {exc}\n")


if __name__ == "__main__":
    main()
