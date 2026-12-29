"""Board images assembled in private files, no device access or firmware needed."""
from dataclasses import replace
import io
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import board_image as board


A = board.Root(Path("a.img"), 264192, 782336, "a" * 32, 400556032, "loader")
B = board.Root(Path("b.img"), 264192, 1830912, "b" * 32, 937426944, "loader")
ESP = 262144


class BoardTests(unittest.TestCase):
    def test_wake_trace_is_selected_only_by_explicit_option(self):
        def read(_, name):
            return name.encode()

        with patch.object(board, "read_firmware", side_effect=read):
            regular = board.boot_regions(Path("."))
            trace = board.boot_regions(Path("."), trace_wake=True)
            self.assertEqual(regular[0], trace[0])
            self.assertEqual(regular[1], ("u-boot.itb", board.FIT_START, b"u-boot.itb"))
            self.assertEqual(trace[1], (board.TRACE_FIT, board.FIT_START, board.TRACE_FIT.encode()))

    def test_compact_and_full_size_layouts(self):
        for roots, sectors in [([A], None), ([A, B], None), ([B, A], 122142720)]:
            disk, size, parts = board.layout(roots, ESP, sectors)
            self.assertEqual(board.layout(roots, ESP, sectors), (disk, size, parts))
            if sectors:
                self.assertEqual(size, sectors)
            self.assertEqual(len(parts), len(roots) + 1)
            self.assertEqual(len({p["uuid"] for p in parts}), len(parts))
            self.assertEqual(parts[0]["start"], 65536)
            self.assertEqual(parts[1]["start"], 327680)
            self.assertEqual(parts[1]["name"], "REDOX" if len(roots) == 1 else "REDOX_A")
            self.assertGreaterEqual(parts[1]["size"], max(r.sectors for r in roots))
            self.assertEqual(parts[-1]["size"], parts[1]["size"])
            end = 34
            for part in parts:
                self.assertEqual(part["start"] % 2048, 0)
                self.assertGreaterEqual(part["start"], end)
                end = part["start"] + part["size"]
            self.assertLessEqual(end + 33, size)
        self.assertNotEqual(board.layout([A, B], ESP)[0], board.layout([B, A], ESP)[0])

    def test_reject_duplicate_roots_different_loaders_and_short_disk(self):
        for roots in [[], [A, A], [A, replace(B, loader="new")], [A, B, A]]:
            with self.assertRaises(ValueError):
                board.layout(roots, ESP)
        for size in [0, -1, 327680 + 2 * B.sectors, 1 << 64]:
            with self.assertRaises(ValueError):
                board.layout([A, B], ESP, size)

    def test_fresh_esp_record(self):
        disk = uuid.UUID(hex="2" * 32)
        files = board.slot_files(disk, "b", 2)
        self.assertEqual(files["env"], b"REDOX_SLOT_DISK=" + b"2" * 32 + b"\n")
        self.assertEqual(len(files["slot"]), 256)
        self.assertIn(b"default=b\ntry=a\ntries=2\n", files["slot"])
        self.assertNotIn(b"try=", board.slot_files(disk, "a", 0)["slot"])
        for slot, count in [("other", 0), ("b", -1), ("a", 2**32)]:
            with self.assertRaises(ValueError):
                board.slot_files(disk, slot, count)

    def test_input_partition_types_alignment_and_end(self):
        esp = dict(name="EFI", start=2048, size=ESP, type=board.EFI)
        fs = dict(name="REDOX", start=A.start, size=A.sectors, type=board.LINUX)
        table = dict(label="gpt", unit="sectors", sectorsize=512, partitions=[esp, fs])
        self.assertEqual(board.source_parts(table, 512 << 20), (esp, fs))
        for bad in [dict(fs, type=board.EFI), dict(fs, start=A.start-1),
                    dict(fs, start=A.start+1), dict(fs, size=2*A.sectors)]:
            with self.assertRaises(ValueError):
                board.source_parts(dict(table, partitions=[esp, bad]), 512 << 20)

    def test_extent_boundaries_and_zero_fill(self):
        src = io.BytesIO(b"before" + board.ZERO + b"abcafter")
        dst = io.BytesIO()
        count = len(board.ZERO) + 3
        digest = board.extent(src, 6, count, dst)
        self.assertEqual(dst.getvalue(), board.ZERO + b"abc")
        self.assertEqual(board.extent(dst, 0, count), digest)
        with self.assertRaisesRegex(ValueError, "Short read"):
            board.extent(dst, 0, count + 1)

    def test_never_overwrite_existing_outputs_or_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "image"
            for path in [out, Path(tmp) / "image.json"]:
                path.write_bytes(b"saved")
                with self.assertRaisesRegex(ValueError, "unused"):
                    board.build(out, [], None)
                self.assertEqual(path.read_bytes(), b"saved")
                path.unlink()
                path.symlink_to("missing")
                with self.assertRaisesRegex(ValueError, "unused"):
                    board.build(out, [], None)
                self.assertTrue(path.is_symlink())
                path.unlink()

    @unittest.skipUnless(shutil.which("sgdisk") and shutil.which("sfdisk"), "needs GPT tools")
    def test_real_gpt_round_trip_and_boot_flag(self):
        disk, size, parts = board.layout([A, B], ESP)
        with tempfile.TemporaryDirectory() as tmp:
            disk_path = Path(tmp) / "disk.img"
            board.make_gpt(disk_path, disk, size, parts)
            self.assertEqual(disk_path.stat().st_size, 512 * size)
            gpt = board.table(disk_path)
            board.verify_gpt(gpt, disk, parts)
            gpt["partitions"][0].pop("attrs")
            with self.assertRaisesRegex(ValueError, "boot flag"):
                board.verify_gpt(gpt, disk, parts)
