#!/usr/bin/env python3
"""Swap the TF-A BL31 inside the Pinebook Pro's U-Boot FIT image.

    rebuild-uboot-itb.py BOOT_AREA.bin BL31.elf OUT.itb

BOOT_AREA.bin is a dump of eMMC sectors 0..65535 (U-Boot `mmc read`), whose
u-boot.itb at sector 0x4000 is Manjaro's U-Boot 2021.10 with TF-A v2.5. The
U-Boot binary and device tree are kept; the three BL31 load segments
(0x40000, PMU SRAM 0xff3b0000, M0 SRAM 0xff8c0000) are replaced with those
of BL31.elf, built from TF-A v2.16.0:

    make CROSS_COMPILE=aarch64-unknown-redox- M0_CROSS_COMPILE=arm-none-eabi- \
        PLAT=rk3399 bl31

The ELF file offsets below are those of that build; the asserts check the
version banners. Image data is 8-byte aligned after the FIT header, as
mkimage does. Flash from U-Boot (loady 0x10000000, then
`mmc write 0x10000000 0x4000 <blocks>`) and compare `crc32` of the written
blocks with the printed value. Needs dtc.
"""
import subprocess
import sys
import zlib

ITB_SECTOR = 0x4000
ITB_REGION = 8 << 20

area, elf_path, out = sys.argv[1:4]
old = open(area, "rb").read()[ITB_SECTOR * 512:ITB_SECTOR * 512 + ITB_REGION]
assert old[:4] == bytes.fromhex("d00dfeed"), "no FIT header at sector 0x4000"
hdr = int.from_bytes(old[4:8], "big")
base = (hdr + 3) & ~3


def oldimg(off, size):
    return old[base + off:base + off + size]


uboot = oldimg(0x0, 0xb11f8)
fdt = oldimg(0xd71b8, 0x10fc8)
assert b"v2.5(release)" in oldimg(0xb11f8, 0x22062), "old BL31 banner missing"
assert fdt[:4] == bytes.fromhex("d00dfeed")

elf = open(elf_path, "rb").read()
atf1 = elf[0x10000:0x10000 + 0x22000] + elf[0x32000:0x32000 + 0x49]
atf2 = elf[0x33000:0x33000 + 0x1f58]
atf3 = elf[0x35000:0x35000 + 0x2000]
assert b"v2.16.0(release)" in atf1, "BL31 is not the expected v2.16.0 build"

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
open(out, "wb").write(itb)
print("%s: %d bytes = %#x blocks, crc32 %08x" % (out, len(itb), len(itb) // 512, zlib.crc32(itb)))
