#!/usr/bin/env python3
"""Build a Pinebook Pro U-Boot FIT from the board's boot area and RK3399 BL31.

Accepts the Manjaro 2021.10-2 factory FIT and the port's TF-A 2.16.0
replacement. See docs/firmware.md for exact inputs. Never writes a device.
"""
import argparse
import hashlib
from pathlib import Path
import struct
import subprocess
import zlib

ITB_SECTOR = 0x4000
REFERENCE_SHA256 = "e58acf553533f5c240a141fbd72ad49477bdb2895765db51a6ad62aea6bd133e"
# These validated FIT images have external data in a known order. The
# values are (header size rounded to 4 bytes, FDT offset in external data).
KNOWN_FITS = {
    "f1069aedb30f91907fa4367ed2b4450d31f265177f48c4b8d10bae710e0e2485": (1400, 0xd71b8),
    REFERENCE_SHA256: (1392, 0xd71a0),
}
FIT_BYTES = 0x744 * 512
# TF-A plat/rockchip/rk3399/include/{shared,plat.ld.S}: TZRAM from
# BL31_BASE, reserved PMUSRAM, then SRAM shared with the Cortex-M0.
REGIONS = ((0x40000, 0x100000), (0xff3b0000, 0xff3b2000), (0xff8c0000, 0xff8f0000))
ELF64 = struct.Struct("<16sHHIQQQIHHHHHH")
PHDR = struct.Struct("<IIQQQQQQ")


def board_images(path):
    with path.open("rb") as stream:
        # A FIT-only backup contains no unrelated disk sectors.
        if path.stat().st_size != FIT_BYTES:
            stream.seek(ITB_SECTOR * 512)
        fit = stream.read(FIT_BYTES)
    digest = hashlib.sha256(fit).hexdigest()
    if digest not in KNOWN_FITS:
        raise ValueError(f"unknown or truncated FIT (sha256 {digest})")
    base, offset = KNOWN_FITS[digest]
    return fit[base:base + 0xb11f8], fit[base + offset:base + offset + 0x10fc8]


def load_segments(elf):
    """Collect file-backed PT_LOAD bytes by physical destination, omitting BSS."""
    if len(elf) < ELF64.size:
        raise ValueError("truncated ELF header")
    ident, kind, machine, version, entry, phoff, _, _, size, stride, count, *_ = ELF64.unpack_from(elf)
    if (ident[:7] != b"\x7fELF\x02\x01\x01" or (kind, machine, version) != (2, 183, 1)
            or entry != REGIONS[0][0]):
        raise ValueError("expected a little-endian AArch64 BL31 executable at 0x40000")
    if (size != ELF64.size or stride != PHDR.size or phoff < size
            or phoff + count * stride > len(elf)):
        raise ValueError("invalid ELF program header table")
    loads = []
    for i in range(count):
        kind, flags, offset, _, addr, filesz, memsz, _ = PHDR.unpack_from(elf, phoff + i * stride)
        if kind != 1:
            continue
        if filesz > memsz or offset + filesz > len(elf):
            raise ValueError(f"invalid PT_LOAD file range at {addr:#x}")
        if memsz:
            loads.append((addr, memsz, flags, elf[offset:offset + filesz]))
    images = {base: bytearray() for base, _ in REGIONS}
    end = 0
    for addr, memsz, flags, data in sorted(loads):
        if addr < end:
            raise ValueError(f"overlapping PT_LOAD at {addr:#x}")
        end = addr + memsz
        for base, limit in REGIONS:
            if base <= addr and end <= limit:
                break
        else:
            raise ValueError(f"PT_LOAD outside RK3399 firmware memory at {addr:#x}")
        if not data:
            continue
        if addr == entry and not flags & 1:
            raise ValueError("BL31 entry is not executable")
        image = images[base]
        if not image and addr != base:
            raise ValueError(f"missing start of segment at {base:#x}")
        image.extend(bytes(addr - base - len(image)))
        image.extend(data)
    if not all(images.values()):
        raise ValueError("BL31 must populate TZRAM, PMU SRAM and M0 SRAM")
    if b"v2.16.0(release)" not in images[entry]:
        raise ValueError("expected the TF-A v2.16.0 release banner")
    return tuple(bytes(image) for image in images.values())


def build(uboot, fdt, segments):
    atf1, atf2, atf3 = segments
    imgs = [("uboot", uboot), ("atf_1", atf1), ("atf_2", atf2), ("atf_3", atf3), ("fdt_1", fdt)]
    offs = {}
    o = 0
    for n, d in imgs:
        offs[n] = (o, len(d))
        o = (o + len(d) + 7) & ~7


    def node(n, extra):
        off, size = offs[n]
        return "\t\t%s {\n\t\t\tdata-size = <%#x>;\n\t\t\tdata-offset = <%#x>;\n%s\t\t};\n" % (n, size, off, extra)


    atf = ('\t\t\tdescription = "ARM Trusted Firmware";\n\t\t\ttype = "firmware";\n'
           '\t\t\tarch = "arm64";\n\t\t\tos = "arm-trusted-firmware";\n\t\t\tcompression = "none";\n')
    dts = ('/dts-v1/;\n/ {\n\ttimestamp = <0x61c74755>;\n'
           '\tdescription = "FIT image for U-Boot with bl31 (TF-A)";\n\t#address-cells = <0x01>;\n\timages {\n')
    dts += node("uboot", '\t\t\tdescription = "U-Boot (64-bit)";\n\t\t\ttype = "standalone";\n'
                '\t\t\tos = "U-Boot";\n\t\t\tarch = "arm64";\n\t\t\tcompression = "none";\n\t\t\tload = <0x200000>;\n')
    dts += node("atf_1", atf + "\t\t\tload = <0x40000>;\n\t\t\tentry = <0x40000>;\n")
    dts += node("atf_2", atf + "\t\t\tload = <0xff3b0000>;\n")
    dts += node("atf_3", atf + "\t\t\tload = <0xff8c0000>;\n")
    dts += node("fdt_1", '\t\t\tdescription = "rk3399-pinebook-pro.dtb";\n\t\t\ttype = "flat_dt";\n'
                '\t\t\tcompression = "none";\n')
    dts += ('\t};\n\tconfigurations {\n\t\tdefault = "config_1";\n\t\tconfig_1 {\n'
            '\t\t\tdescription = "rk3399-pinebook-pro.dtb";\n\t\t\tfirmware = "atf_1";\n'
            '\t\t\tloadables = "uboot", "atf_2", "atf_3";\n\t\t\tfdt = "fdt_1";\n\t\t};\n\t};\n};\n')
    h = subprocess.run(["dtc", "-I", "dts", "-O", "dtb", "-"], input=dts.encode(),
                       capture_output=True, check=True).stdout
    h += b"\0" * (((len(h) + 3) & ~3) - len(h))
    itb = h + b"".join(d + b"\0" * ((-len(d)) % 8) for _, d in imgs)
    itb += b"\0" * ((-len(itb)) % 512)
    if len(itb) > FIT_BYTES:
        raise ValueError("FIT exceeds the known board image footprint")
    return itb


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("boot_area", type=Path)
    parser.add_argument("bl31", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--require-reference", action="store_true",
                        help="write only if identical to the hardware-tested FIT")
    parser.add_argument("--extract-dtb", type=Path,
                        help="also save the verified input FIT's device tree to a new file")
    args = parser.parse_args()
    try:
        if args.extract_dtb and (args.extract_dtb.resolve() == args.output.resolve()
                                 or args.extract_dtb.exists() or args.extract_dtb.is_symlink()):
            raise ValueError("Device tree needs its own new output file")
        uboot, dtb = board_images(args.boot_area)
        itb = build(uboot, dtb, load_segments(args.bl31.read_bytes()))
        digest = hashlib.sha256(itb).hexdigest()
        if args.require_reference and digest != REFERENCE_SHA256:
            raise ValueError(f"FIT differs from hardware-tested image (sha256 {digest})")
        with args.output.open("xb") as stream:
            stream.write(itb)
        if args.extract_dtb:
            with args.extract_dtb.open("xb") as stream:
                stream.write(dtb)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.error(str(error))
    print(f"{args.output}: {len(itb)} bytes = {len(itb) // 512:#x} blocks, "
          f"crc32 {zlib.crc32(itb):08x}, sha256 {digest}")


if __name__ == "__main__":
    main()
