#!/usr/bin/env python3
"""Prepare a regular-file live image from pinned userspace and the port builds."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parent.parent


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fetch", action="store_true", help="download the pinned image if absent")
    parser.add_argument("--output", type=Path, default=ROOT / ".build/full-boot")
    parser.add_argument("--libc", type=Path, help="replace /usr/lib/libc.so with a source-built library")
    args = parser.parse_args()
    origin = json.loads((ROOT / "upstream-live-image.json").read_text())
    build = ROOT / ".build"
    build.mkdir(exist_ok=True)
    archive = build / "redox-server-aarch64-upstream.iso.zst"
    if not archive.exists():
        if not args.fetch:
            raise SystemExit(f"Missing {archive}; use --fetch to download it")
        subprocess.run(["curl", "--fail", "--location", "--retry", "3", origin["url"],
                        "--output", str(archive)], check=True)
    if digest(archive) != origin["sha256"]:
        raise SystemExit("Pinned userspace archive checksum mismatch")
    kernel = build / "kernel/kernel"
    bootloader = build / "bootloader/bootloader-live.efi"
    dtb = build / "board/rk3399-pinebook-pro.dtb"
    if not kernel.is_file() or not bootloader.is_file() or not dtb.is_file():
        raise SystemExit("Build the kernel, bootloader and board DTB first")
    libc_provenance = None
    if args.libc:
        if not args.libc.is_file():
            raise SystemExit("--libc must be a regular library file")
        libc_provenance = json.loads(args.libc.with_name("provenance.json").read_text())
        if libc_provenance["libc_sha256"] != digest(args.libc):
            raise SystemExit("libc build provenance does not match the supplied library")
    environment = os.environ.copy()
    environment["CARGO_TARGET_DIR"] = str(build / "host-tools-target")
    cargo = [str(build / "toolchain/bin/cargo")] if (build / "toolchain/bin/cargo").exists() else ["cargo"]
    command = cargo + ["build", "--locked", "--release", "--manifest-path", str(ROOT / "tools/redoxfs-image/Cargo.toml")]
    if (build / "offline.toml").exists():
        command += ["--offline", "--config", str(build / "offline.toml")]
    subprocess.run(command, env=environment, check=True, cwd=ROOT)
    board_check = cargo + ["run", "--locked", "--manifest-path", str(ROOT / "tests/dtb/Cargo.toml"),
                           "--bin", "check-board-dtb"]
    if (build / "offline.toml").exists():
        board_check += ["--offline", "--config", str(build / "offline.toml")]
    subprocess.run(board_check + ["--", str(dtb)], env=environment, check=True, cwd=ROOT)
    tool = build / "host-tools-target/release/redoxfs-image"
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    image = output / "redox-pinebookpro-live.img"
    temporary = image.with_suffix(".img.partial")
    with temporary.open("wb") as stream:
        subprocess.run(["zstd", "--decompress", "--stdout", str(archive)], stdout=stream, check=True)
    table = json.loads(subprocess.check_output(["sfdisk", "--json", str(temporary)], text=True))["partitiontable"]
    sector = table["sectorsize"]
    efi = next(p for p in table["partitions"] if p["type"].upper() == "C12A7328-F81F-11D2-BA4B-00A0C93EC93B")
    rootfs = next(p for p in table["partitions"] if p.get("name") == "REDOX")
    root_offset = rootfs["start"] * sector
    subprocess.run([str(tool), str(temporary), str(root_offset), "put", "/usr/lib/boot/kernel", str(kernel)], check=True)
    verified = output / "verified-kernel"
    subprocess.run([str(tool), str(temporary), str(root_offset), "get", "/usr/lib/boot/kernel", str(verified)], check=True)
    if digest(verified) != digest(kernel):
        raise SystemExit("Readback of injected kernel differs")
    if args.libc:
        subprocess.run([str(tool), str(temporary), str(root_offset), "put", "/usr/lib/libc.so", str(args.libc)], check=True)
        verified_libc = output / "verified-libc.so"
        subprocess.run([str(tool), str(temporary), str(root_offset), "get", "/usr/lib/libc.so", str(verified_libc)], check=True)
        if digest(verified_libc) != digest(args.libc):
            raise SystemExit("Readback of injected libc differs")
    fat_image = f"{temporary}@@{efi['start'] * sector}"
    subprocess.run(["mcopy", "-o", "-i", fat_image, str(bootloader), "::/EFI/BOOT/BOOTAA64.EFI"], check=True)
    verified_efi = output / "verified-bootloader.efi"
    subprocess.run(["mcopy", "-o", "-i", fat_image, "::/EFI/BOOT/BOOTAA64.EFI", str(verified_efi)], check=True)
    if digest(verified_efi) != digest(bootloader):
        raise SystemExit("Readback of injected EFI loader differs")
    subprocess.run(["mcopy", "-o", "-i", fat_image, str(dtb), "::/rk3399-pinebook-pro.dtb"], check=True)
    verified_dtb = output / "verified-board.dtb"
    subprocess.run(["mcopy", "-o", "-i", fat_image, "::/rk3399-pinebook-pro.dtb", str(verified_dtb)], check=True)
    if digest(verified_dtb) != digest(dtb):
        raise SystemExit("Readback of injected board DTB differs")
    temporary.replace(image)
    subprocess.run([str(ROOT / "scripts/export-kernel-patch.sh")], check=True)
    subprocess.run([str(ROOT / "scripts/export-bootloader-patch.sh")], check=True)
    provenance = {
        "upstream_userspace": origin,
        "kernel_base_revision": subprocess.check_output(["git", "-C", str(ROOT / "kernel"), "rev-parse", "HEAD"], text=True).strip(),
        "kernel_patch_sha256": digest(ROOT / "redox/recipes/core/kernel/pinebookpro.patch"),
        "kernel_sha256": digest(kernel),
        "bootloader_sha256": digest(bootloader),
        "bootloader_base_revision": subprocess.check_output(["git", "-C", str(ROOT / "bootloader"), "rev-parse", "HEAD"], text=True).strip(),
        "bootloader_patch_sha256": digest(ROOT / "redox/recipes/core/bootloader/pinebookpro.patch"),
        "board_dtb_sha256": digest(dtb),
        "board_dtb_source": json.loads((ROOT / "linux-board-dtb.json").read_text()),
        "image_sha256": digest(image),
        "root_partition_offset_bytes": root_offset,
        "efi_partition_offset_bytes": efi["start"] * sector,
        "physical_pinebookpro_boot_verified": False,
    }
    if libc_provenance is not None:
        provenance["source_built_libc"] = libc_provenance
    (output / "provenance.json").write_text(json.dumps(provenance, indent=2) + "\n")
    print(f"Prepared {image}; physical Pinebook Pro boot remains unverified")


if __name__ == "__main__":
    main()
