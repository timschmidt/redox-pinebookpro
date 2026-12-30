"""Exercise the serial transfer guard and inactive-slot checks without a disk."""
import hashlib
import io
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
import stage_board as board
stage = runpy.run_path(str(SCRIPTS / "pbp-stage.py"))

BOOT = "disk: /scheme/disk.emmc/0\nrunning: slot B\ndefault: slot B\n"


class StageTests(unittest.TestCase):
    def test_normal_opposite_slot_only(self):
        board.check_target(BOOT, "A")
        for report in (BOOT.replace("emmc", "sd"), BOOT.replace("slot B", "slot A"),
                       BOOT.replace("slot B", "slot B (trial boot, confirmed)"),
                       BOOT.replace("default: slot B", "default: slot A"),
                       BOOT + "next boot: trial of slot A (0 boots left)\n", ""):
            with self.assertRaises(ValueError):
                board.check_target(report, "A")
        for slot in ("B", "C", ""):
            with self.assertRaises(ValueError):
                board.check_target(BOOT, slot)

    def test_uart_carries_slot_and_digest_before_python_runs(self):
        token = "c" * 24
        digest = hashlib.sha256(b"example").hexdigest()
        line = stage["command"]("10.42.0.139", "10.42.0.1", 24000, "A", token, 7, digest)
        self.assertEqual(len(line.splitlines()), 1)
        self.assertLess(len(line), 4096)
        code = line.removeprefix(b'python3 -c "').removesuffix(b'"\r')
        compile(code, "<board>", "exec")
        self.assertLess(code.index(digest.encode()), code.index(b"subprocess.run"))
        self.assertIn(b"['python3',m,p,'A']", code)

    def test_evidence_for_the_same_manual_trial(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            (tmp / "trial").mkdir()
            image = tmp / "image"
            image.write_bytes(b"root")
            (tmp / "install.json").write_text(json.dumps(dict(status="passed", stage_first=True,
                update_sha256=hashlib.sha256(b"root").hexdigest())))
            result = tmp / "trial/result.json"
            result.write_text("{}")
            with self.assertRaises(ValueError):
                stage["check_evidence"](image, tmp)
            result.write_text(json.dumps({"verified_slots": dict(manual_confirmation=True,
                                                                trial_confirmed=True)}))
            stage["check_evidence"](image, tmp)
            with self.assertRaises(ValueError):
                stage["check_evidence"](image, tmp, production=True)
            result.write_text(json.dumps({"verified_slots": dict(trial_confirmed=True)}))
            with self.assertRaises(ValueError):
                stage["check_evidence"](image, tmp, production=True)
            result.write_text(json.dumps({"verified_slots": dict(manual_confirmation=False,
                                                                trial_confirmed=True)}))
            stage["check_evidence"](image, tmp, production=True)
            with self.assertRaises(ValueError):
                stage["check_evidence"](image, tmp)
            image.write_bytes(b"changed")
            with self.assertRaises(ValueError):
                stage["check_evidence"](image, tmp, production=True)

    def test_zeros_and_short_or_different_root(self):
        data = b"x" * (1 << 20) + bytes(2 << 20)
        digest = hashlib.sha256(data).hexdigest()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "root"
            board.unpack(io.BytesIO(data), root, len(data), digest)
            self.assertEqual(root.read_bytes(), data)
            for i, bad in enumerate((data[:-1], b"y" + data[1:])):
                with self.assertRaises(ValueError):
                    board.unpack(io.BytesIO(bad), root.with_name(str(i)), len(data), digest)

    def test_no_stage_after_slot_change_and_no_scheduling(self):
        def attempt(reports, production=False):
            calls = []
            def fake(args, **kwargs):
                self.assertEqual(args[1:3], ["--disk", board.DISK])
                calls.append(args[3])
                out = next(reports) if args[3] == "status" else "slot A staged, boot selection unchanged"
                return subprocess.CompletedProcess(args, 0, out.encode(), b"")
            with tempfile.TemporaryDirectory() as tmp:
                package = Path(tmp) / "transfer.pyz"
                with zipfile.ZipFile(package, "w") as archive:
                    if production:
                        archive.writestr("production", b"")
                    for guest in board.PRODUCTION_FILES if production else board.FILES:
                        archive.writestr(guest[1:], b"simulated")
                    archive.writestr("root.img", b"root")
                    archive.writestr("root.sha256", hashlib.sha256(b"root").hexdigest())
                with patch.object(board.subprocess, "run", fake), patch("builtins.print"):
                    try:
                        board.stage(package, "A")
                    except ValueError:
                        self.assertNotIn("stage", calls)
                        raise
            return calls
        with self.assertRaises(ValueError):
            attempt(iter([BOOT, BOOT + "next boot: trial of slot A (1 boots left)\n"]))
        calls = attempt(iter([BOOT, BOOT, BOOT]))
        self.assertEqual(calls, ["status", "status", "stage"] + ["compare"] * 6 + ["status"])
        calls = attempt(iter([BOOT, BOOT, BOOT]), production=True)
        self.assertEqual(calls, ["status", "status", "stage"] + ["compare"] * 5 + ["status"])
