#!/usr/bin/env python3
"""Assemble an RK3399 boot disk in a new regular file, without mounting any image."""
import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import uuid

from board_firmware import FIT_START, LOADER_START, TRACE_FIT, read_firmware
from persistent_image import ROOT, image_tool, partitions, redoxfs, sha256

SECTOR = 512
MIB = 2048  # sectors
ESP_START = 32 * MIB
EFI = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
LINUX = "0FC63DAF-8483-4772-8E79-3D69D8477DE4"
BOOT = "::/EFI/BOOT/BOOTAA64.EFI"
ZERO = bytes(1 << 20)


@dataclass(frozen=True)
class Root:
    image: Path
    start: int
    sectors: int
    uuid: str
    size: int
    loader: str


def extent(source, start, length, target=None):
    """Copy a byte range into an empty region and/or compute its digest."""
    digest = hashlib.sha256()
    source.seek(start)
    while length:
        data = source.read(min(len(ZERO), length))
        if not data:
            raise ValueError("Short read from disk image")
        digest.update(data)
        if target is not None:
            if data == ZERO:
                target.seek(len(data), os.SEEK_CUR)
            else:
                target.write(data)
        length -= len(data)
    return digest.hexdigest()


def table(image):
    check = subprocess.check_output(["sgdisk", "-v", image], env={**os.environ, "LC_ALL": "C"})
    if b"No problems found" not in check:
        raise ValueError(f"Bad GPT in {image}")
    return json.loads(subprocess.check_output(["sfdisk", "--json", image]))["partitiontable"]


def source_parts(gpt, length):
    partitions(gpt, length)
    if gpt["sectorsize"] != SECTOR:
        raise ValueError("The Pinebook Pro needs 512-byte sectors")
    parts = {p.get("name"): p for p in gpt["partitions"]}
    for name, kind in (("EFI", EFI), ("REDOX", LINUX)):
        p = parts[name]
        if p["type"].upper() != kind or p["start"] % MIB or p["size"] % MIB:
            raise ValueError(f"Unexpected type or alignment for {name}")
    return parts["EFI"], parts["REDOX"]


def fat(esp, program, *args):
    # Fix mtools directory entry timestamps, including those for the new
    # redox/ directory. Work on a separate copy of just the ESP.
    return subprocess.check_output(
        [program, "-i", esp, *args],
        env={**os.environ, "TZ": "UTC", "LC_ALL": "C", "SOURCE_DATE_EPOCH": "946684800"})


def inspect(image, tool, directory, ab):
    directory.mkdir()
    image = image.absolute()
    if not image.is_file():
        raise ValueError(f"Expected a regular input image at {image}")
    efi, root = source_parts(table(image), image.stat().st_size)
    esp = directory / "efi.img"
    with image.open("rb") as source, esp.open("xb") as output:
        size = efi["size"] * SECTOR
        extent(source, efi["start"] * SECTOR, size, output)
        output.truncate(size)
    # Reject existing overrides and unexpected files from a used ESP.
    for parent, child in [("::", "::/EFI/"), ("::/EFI", "::/EFI/BOOT/"), ("::/EFI/BOOT", BOOT)]:
        if fat(esp, "mdir", "-b", parent).decode().strip().upper() != child:
            raise ValueError("Expected a fresh persistent image with only BOOTAA64.EFI")
    loader = fat(esp, "mcopy", BOOT, "-")
    pe = int.from_bytes(loader[60:64], "little")
    if loader[:2] != b"MZ" or loader[pe:pe + 6] != b"PE\0\0\x64\xaa":
        raise ValueError("Expected an ARM64 EFI executable")

    offset, length = root["start"] * SECTOR, root["size"] * SECTOR
    info = subprocess.check_output([tool, image, str(offset), "info", str(length)], text=True)
    fields = dict(line.split("=", 1) for line in info.splitlines())
    identity = uuid.UUID(hex=fields["uuid"])
    if not identity.int or not 0 < int(fields["size"]) <= length:
        raise ValueError(f"Invalid RedoxFS extent in {image}")
    path = directory / "bootloader.efi"
    redoxfs(tool, image, offset, "get", "/usr/lib/boot/bootloader.efi", path)
    if loader != path.read_bytes():
        raise ValueError(f"EFI and installed bootloaders differ in {image}")
    if ab:
        manager = directory / "redox-slot"
        redoxfs(tool, image, offset, "get", "/usr/bin/redox-slot", manager)
        if b"REDOX_SLOT_DISK" not in manager.read_bytes():
            raise ValueError(f"Rebuild {image} with boot disk awareness before using it in A/B")
    return esp, Root(image, root["start"], root["size"], identity.hex, int(fields["size"]),
                     sha256(path))


def layout(roots, esp_sectors, sectors=None):
    if len(roots) not in (1, 2) or len({r.uuid for r in roots}) != len(roots):
        raise ValueError("Use one or two images with distinct RedoxFS UUIDs")
    if len({r.loader for r in roots}) != 1:
        raise ValueError("Both slots must use the same EFI loader")
    first = ESP_START + esp_sectors
    minimum = max(r.sectors for r in roots)
    if sectors is None:
        sectors = first + minimum * len(roots) + MIB
    # Leave space for the backup GPT. Larger media give both slots room
    # to grow without changing either source filesystem.
    span = (sectors - 34 - first) // (len(roots) * MIB) * MIB
    if span < minimum or sectors > (1 << 63) // SECTOR - 1:
        raise ValueError("Invalid disk size or insufficient room for the roots")
    names = ["REDOX"] if len(roots) == 1 else ["REDOX_A", "REDOX_B"]
    spec = [("EFI", EFI, ESP_START, esp_sectors)]
    spec += [(name, LINUX, first + i * span, span) for i, name in enumerate(names)]
    # Stable for a given ordered set of root identities and disk size.
    seed = "/".join(["pinebookpro", str(sectors), *(r.uuid for r in roots)])
    disk_id = uuid.uuid5(uuid.NAMESPACE_OID, seed)
    parts = [dict(name=name, type=kind, start=start, size=count,
                  uuid=str(uuid.uuid5(disk_id, name))) for name, kind, start, count in spec]
    return disk_id, sectors, parts


def slot_files(disk_id, default, tries):
    if default not in ("a", "b") or not 0 <= tries <= 0xffffffff:
        raise ValueError("Invalid slot or trial count")
    state = f"# Redox A/B system slots; see redox-slot\ndefault={default}\n"
    if tries:
        state += f"try={'b' if default == 'a' else 'a'}\ntries={tries}\n"
    return {"slot": state.encode().ljust(256, b"\n"),
            "env": f"REDOX_SLOT_DISK={disk_id.hex}\n".encode()}


def add_slot_files(esp, files):
    fat(esp, "mmd", "::/redox")
    for name, data in files.items():
        src = esp.parent / name
        src.write_bytes(data)
        guest = f"::/redox/{name}"
        fat(esp, "mcopy", src, guest)
        if fat(esp, "mcopy", guest, "-") != data:
            raise ValueError(f"Failed to verify {guest}")


def make_gpt(path, disk_id, sectors, parts):
    with path.open("xb") as f:
        f.truncate(sectors * SECTOR)
    args = ["sgdisk", "-o", "-U", str(disk_id)]
    for n, part in enumerate(parts, 1):
        start = part["start"]
        args += ["-n", f"{n}:{start}:{start + part['size'] - 1}", "-t", f"{n}:{part['type']}",
                 "-c", f"{n}:{part['name']}", "-u", f"{n}:{part['uuid']}"]
    # U-Boot's distro boot scans partitions marked bootable.
    subprocess.run([*args, "-A", "1:set:2", path], check=True, stdout=subprocess.DEVNULL)


def verify_gpt(gpt, disk_id, parts):
    if (gpt["label"] != "gpt" or gpt["sectorsize"] != SECTOR or gpt["unit"] != "sectors"
            or uuid.UUID(gpt["id"]) != disk_id or len(gpt["partitions"]) != len(parts)
            or "LegacyBIOSBootable" not in gpt["partitions"][0].get("attrs", "")):
        raise ValueError("Bad output GPT or missing ESP boot flag")
    for expected, actual in zip(parts, gpt["partitions"]):
        if any(str(actual[k]).upper() != str(expected[k]).upper()
               for k in ("name", "start", "size", "type", "uuid")):
            raise ValueError(f"Bad output partition {expected['name']}")


def boot_regions(firmware, *, trace_wake=False):
    fit = TRACE_FIT if trace_wake else "u-boot.itb"
    return [(name, start, read_firmware(firmware, name)) for name, start in
            [("loader.bin", LOADER_START), (fit, FIT_START)]]


def assemble(tmp, images, firmware, default, tries, sectors, trace_wake=False):
    ab = len(images) == 2
    if not ab and (tries or default != "a"):
        raise ValueError("Slot settings require --slot-b")
    blobs = boot_regions(firmware, trace_wake=trace_wake)
    tool = image_tool()
    inputs = [inspect(path, tool, tmp / str(i), ab) for i, path in enumerate(images)]
    esp = inputs[0][0]
    roots = [r for _, r in inputs]
    disk_id, sectors, parts = layout(roots, esp.stat().st_size // SECTOR, sectors)
    if ab:
        add_slot_files(esp, slot_files(disk_id, default, tries))
    path = tmp / "disk.img"
    make_gpt(path, disk_id, sectors, parts)
    regions = []
    with path.open("r+b") as out:
        for name, start, data in blobs:
            if start < 34 * SECTOR or start + len(data) > ESP_START * SECTOR:
                raise ValueError("Firmware exceeds its reserved area")
            out.seek(start)
            out.write(data)
            regions.append(dict(name=name, offset=start, bytes=len(data),
                                sha256=hashlib.sha256(data).hexdigest()))
        for i, part in enumerate(parts):
            offset = SECTOR * part["start"]
            out.seek(offset)
            if i == 0:
                source, start, length = esp, 0, esp.stat().st_size
            else:
                root = roots[i - 1]
                source, start, length = root.image, root.start * SECTOR, root.sectors * SECTOR
                part.update(redoxfs_uuid=root.uuid, redoxfs_bytes=root.size)
            with source.open("rb") as f:
                digest = extent(f, start, length, out)
            regions.append(dict(name=part["name"], offset=offset, bytes=length, sha256=digest))
        out.flush()
        os.fsync(out.fileno())
    verify_gpt(table(path), disk_id, parts)
    with path.open("rb") as f:
        for region in regions:
            if extent(f, region["offset"], region["bytes"]) != region["sha256"]:
                raise ValueError(f"Readback differs for {region['name']}")
    report = dict(format=1, sector_bytes=SECTOR, sectors=sectors, disk_uuid=str(disk_id),
                  partitions=parts, copied_regions=regions, efi_sha256=roots[0].loader,
                  image_sha256=sha256(path))
    if ab:
        report["slots"] = dict(default=default, trial_attempts=tries, disk_id=disk_id.hex)
    return path, report


def build(output, images, firmware, **options):
    output = output.absolute()
    manifest = output.with_name(output.name + ".json")
    if any(p.exists() or p.is_symlink() for p in (output, manifest)):
        raise ValueError("Choose unused paths for the board image and its .json manifest")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        path, report = assemble(Path(tmp), images, firmware, **options)
        meta = path.with_suffix(".json")
        meta.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
        os.link(meta, manifest)
        try:
            os.link(path, output)
        except OSError:
            if manifest.samefile(meta):
                manifest.unlink()
            raise
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", type=Path, required=True, help="persistent Make image for root A")
    parser.add_argument("--slot-b", type=Path, help="a second independent persistent Make image")
    parser.add_argument("--default", choices=["a", "b"], default="a")
    parser.add_argument("--tries", type=int, default=0, help="trial boots of the other slot")
    parser.add_argument("--sectors", type=int, help="exact target disk size in 512-byte sectors")
    parser.add_argument("--firmware", type=Path, default=ROOT / ".build/board-firmware")
    parser.add_argument("--trace-wake", action="store_true",
                        help="select the diagnostic wake-trace FIT instead of the normal FIT")
    parser.add_argument("--output", type=Path, required=True, help="new image path, never a device")
    args = parser.parse_args()
    try:
        report = build(args.output, [args.image] + ([args.slot_b] if args.slot_b else []),
                       args.firmware, default=args.default, tries=args.tries, sectors=args.sectors,
                       trace_wake=args.trace_wake)
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        parser.error(str(exc))
    print(f"{report['image_sha256']}  {args.output}")


if __name__ == "__main__":
    main()
