#!/usr/bin/env python3
"""Prelink libc.so's DT_RELR relative relocations for one load address.

Usage: prelink-relr.py LIBC_SO BASE

exec loads the dynamic linker, which is libc.so itself, at a fixed address
(redox-rt: the lowest free address of the new address space, 0x1000). Adding
BASE to every DT_RELR target in the file then leaves ld.so nothing to write
at startup when it was loaded there: it reads BASE back from the
.relibc_prelink section and applies only the difference (all of it, when
loaded elsewhere, e.g. run as a command). Unrelocated, libc's 1 MB of
pointer-bearing read-only data was copied page by page by copy-on-write
faults in every process.

ELF64 little-endian only (others are left alone). Refuses a file that is
already prelinked.
"""
import struct
import sys

PT_LOAD = 1
PT_DYNAMIC = 2
DT_NULL = 0
DT_RELRSZ = 35
DT_RELR = 36
MASK64 = (1 << 64) - 1


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__.strip().splitlines()[2])
    path, base = sys.argv[1], int(sys.argv[2], 0)
    with open(path, "rb") as f:
        data = bytearray(f.read())
    if data[:4] != b"\x7fELF":
        sys.exit(f"{path}: not an ELF file")
    if data[4] != 2 or data[5] != 1:
        print(f"{path}: not ELF64 little-endian, left unprelinked")
        return

    e_phoff, e_shoff = struct.unpack_from("<QQ", data, 0x20)
    e_phentsize, e_phnum, e_shentsize, e_shnum, e_shstrndx = struct.unpack_from(
        "<HHHHH", data, 0x36
    )

    loads = []
    dynamic = None
    for i in range(e_phnum):
        p_type, _flags, p_offset, p_vaddr, _paddr, p_filesz, _memsz, _align = (
            struct.unpack_from("<IIQQQQQQ", data, e_phoff + i * e_phentsize)
        )
        if p_type == PT_LOAD:
            loads.append((p_vaddr, p_offset, p_filesz))
        elif p_type == PT_DYNAMIC:
            dynamic = (p_offset, p_filesz)

    def file_offset(vaddr):
        for seg_vaddr, seg_offset, seg_filesz in loads:
            if seg_vaddr <= vaddr < seg_vaddr + seg_filesz:
                return seg_offset + vaddr - seg_vaddr
        sys.exit(f"{path}: address {vaddr:#x} is not backed by the file")

    # The word ld.so reads the prelink base from.
    shstrtab = struct.unpack_from(
        "<Q", data, e_shoff + e_shstrndx * e_shentsize + 0x18
    )[0]
    marker = None
    for i in range(e_shnum):
        header = e_shoff + i * e_shentsize
        name_offset = shstrtab + struct.unpack_from("<I", data, header)[0]
        name = data[name_offset : data.index(b"\0", name_offset)]
        if name == b".relibc_prelink":
            marker = struct.unpack_from("<Q", data, header + 0x18)[0]
    if marker is None:
        sys.exit(f"{path}: no .relibc_prelink section (ld.so without prelink support)")
    if struct.unpack_from("<Q", data, marker)[0] != 0:
        sys.exit(f"{path}: already prelinked")

    relr = relrsz = None
    if dynamic is not None:
        offset, size = dynamic
        for at in range(offset, offset + size, 16):
            tag, value = struct.unpack_from("<qQ", data, at)
            if tag == DT_NULL:
                break
            if tag == DT_RELR:
                relr = value
            elif tag == DT_RELRSZ:
                relrsz = value

    count = 0

    def relocate(vaddr):
        nonlocal count
        at = file_offset(vaddr)
        (word,) = struct.unpack_from("<Q", data, at)
        struct.pack_into("<Q", data, at, (word + base) & MASK64)
        count += 1

    if relr is not None and relrsz:
        entries = struct.unpack_from(f"<{relrsz // 8}Q", data, file_offset(relr))
        where = None
        for entry in entries:
            if entry & 1 == 0:
                # An address: relocate it, then bitmaps cover the words after it.
                relocate(entry)
                where = entry + 8
            else:
                # A bitmap of the next 63 words.
                bits = entry >> 1
                i = 0
                while bits:
                    if bits & 1:
                        relocate(where + i * 8)
                    bits >>= 1
                    i += 1
                where += 63 * 8

    struct.pack_into("<Q", data, marker, base)
    with open(path, "wb") as f:
        f.write(data)
    print(f"{path}: prelinked {count} relative relocations for {base:#x}")


if __name__ == "__main__":
    main()
