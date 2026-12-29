"""Synthetic RK3399 ELF fixtures. No boot-area backup is required."""
from pathlib import Path
import runpy
import shutil
import tempfile
import unittest

FW = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts/rebuild-uboot-itb.py"))
ELF, PHDR = FW["ELF64"], FW["PHDR"]
load = FW["load_segments"]
BANNER = b"v2.16.0(release)"
SEGMENTS = [(0x40000, BANNER), (0x40020, b"data"), (0xff3b0000, b"pmu"),
            (0xff8c0000, b"m0"), (0xff8c2000, b"")]


def elf(segments=SEGMENTS, machine=183, entry=0x40000):
    header = ELF.pack(b"\x7fELF\x02\x01\x01", 2, machine, 1, entry, ELF.size,
                      0, 0, ELF.size, PHDR.size, len(segments), 0, 0, 0)
    table = bytearray()
    content = bytearray()
    for address, payload in segments:
        offset = len(header) + PHDR.size * len(segments) + len(content)
        table.extend(PHDR.pack(1, 5, offset, address, address, len(payload), len(payload) + 1, 1))
        content.extend(payload)
    return header + table + content


class BoardFirmware(unittest.TestCase):
    def test_physical_placement_not_file_order(self):
        main, pmu, m0 = load(elf(list(reversed(SEGMENTS))))
        self.assertEqual(main, BANNER.ljust(32, b"\0") + b"data")
        self.assertEqual((pmu, m0), (b"pmu", b"m0"))

    def test_rejects_bad_elf(self):
        for image in (b"", elf()[:100], elf()[:-2], elf(machine=62), elf(entry=0x10000),
                      elf(SEGMENTS[:-2]), elf(SEGMENTS + [(0x40001, b"overlap")]),
                      elf(SEGMENTS + [(0xff3b1fff, b"spill")]), elf(SEGMENTS[1:]),
                      elf().replace(BANNER, b"x" * len(BANNER))):
            with self.assertRaises(ValueError):
                load(image)

    def test_known_fit_is_checked_before_extracting(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "board.bin"
            with path.open("wb") as stream:
                stream.seek(0x4000 * 512)
                stream.write(bytes(FW["FIT_BYTES"]))
            with self.assertRaisesRegex(ValueError, "unknown or truncated FIT"):
                FW["board_images"](path)

    @unittest.skipUnless(shutil.which("dtc"), "device tree compiler unavailable")
    def test_fit_uses_external_data_in_spl_order(self):
        parts = load(elf())
        fit = FW["build"](b"uboot", b"fdt", parts)
        self.assertEqual(len(fit) % 512, 0)
        pos = (int.from_bytes(fit[4:8], "big") + 3) & ~3
        for data in (b"uboot", *parts, b"fdt"):
            self.assertEqual(fit[pos:pos + len(data)], data)
            pos += (len(data) + 7) & ~7
        self.assertEqual(fit[pos:], bytes(len(fit) - pos))
