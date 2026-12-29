"""Synthetic RK3399 boot inputs. No boot-area backup or downloads are required."""
import hashlib
import json
import lzma
from pathlib import Path
import runpy
import shutil
import tempfile
import unittest
from unittest.mock import patch

FW = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts/rebuild-uboot-itb.py"))
PUBLIC = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts/board_firmware.py"))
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
    def test_diagnostic_patch_belongs_to_the_pinned_tree(self):
        path = PUBLIC["TRACE_PATCH"]
        series = json.loads((path.parent / "series.json").read_text())
        self.assertEqual(series["base"], PUBLIC["REVISION"])
        self.assertEqual([item["file"] for item in series["patches"]], [path.name])
        self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), PUBLIC["TRACE_PATCH_SHA"])
        size, digest = PUBLIC["FILES"][PUBLIC["TRACE_FIT"]]
        self.assertEqual(size, FW["FIT_BYTES"])
        self.assertNotEqual(digest, FW["REFERENCE_SHA256"])
        compile_bl31 = PUBLIC["compile_bl31"]
        with patch.dict(compile_bl31.__globals__, TRACE_PATCH_SHA="0" * 64):
            with patch("subprocess.run") as run, self.assertRaisesRegex(ValueError, "wake trace patch"):
                compile_bl31(Path("."), Path("out"), {}, trace=True)
            run.assert_not_called()

    def test_public_prefix_checks_input_and_each_extent(self):
        def digest(b):
            return hashlib.sha256(b).hexdigest()

        stream = lzma.compress(b"gptloaderfitunrelated")[:-8]
        extract = PUBLIC["extract"]
        files = {"loader.bin": (6, digest(b"loader")), "factory.itb": (3, digest(b"fit"))}
        fixture = dict(LOADER_START=3, FIT_START=9, FIT_SIZE=3, FILES=files,
                       PREFIX_SIZE=len(stream), PREFIX_SHA=digest(stream))
        with patch.dict(extract.__globals__, fixture):
            self.assertEqual(extract(stream), (b"loader", b"fit"))
            for bad in (stream[:-1], bytes(len(stream)), stream + b"x"):
                with self.assertRaisesRegex(ValueError, "release prefix"):
                    extract(bad)
            for name in files:
                with patch.dict(files, {name: (files[name][0], digest(b"other"))}):
                    with self.assertRaisesRegex(ValueError, name):
                        extract(stream)

    def test_public_firmware_rejects_drift_and_missing_inputs(self):
        self.assertEqual(PUBLIC["FIT_START"], FW["ITB_SECTOR"] * 512)
        self.assertEqual(PUBLIC["FILES"]["u-boot.itb"], (FW["FIT_BYTES"], FW["REFERENCE_SHA256"]))
        self.assertIn(PUBLIC["FILES"]["factory.itb"][1], FW["KNOWN_FITS"])
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            with self.assertRaisesRegex(ValueError, "Incomplete firmware"):
                PUBLIC["source_inputs"](folder, True)
            (folder / "u-boot.itb").write_bytes(bytes(FW["FIT_BYTES"]))
            (folder / "firmware.json").write_text("{}")
            with self.assertRaisesRegex(ValueError, "reference"):
                PUBLIC["read_firmware"](folder, "u-boot.itb")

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

    def test_dtb_extraction_uses_the_approved_fit(self):
        main = FW["main"]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            dtb, out = root / "board.dtb", root / "new.itb"
            source, bl31 = root / "factory.itb", root / "bl31"
            bl31.write_bytes(elf())
            argv = ["rebuild", str(source), str(bl31), str(out), "--extract-dtb", str(dtb)]
            with patch("sys.argv", argv), patch.dict(main.__globals__, {
                    "board_images": lambda path: (b"u-boot", b"verified device tree"),
                    "build": lambda uboot, data, segments: uboot + data}):
                main()
            self.assertEqual(dtb.read_bytes(), b"verified device tree")
            self.assertEqual(out.read_bytes(), b"u-boot" + dtb.read_bytes())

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
