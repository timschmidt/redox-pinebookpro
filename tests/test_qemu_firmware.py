"""QEMU EL3 boot image input and layout checks."""
import hashlib
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import qemu_firmware as qf


class QemuFirmware(unittest.TestCase):
    def test_rom_layout(self):
        first, image = b"bl1", b"fip"
        data = qf.flash(first, image)
        self.assertEqual(data[:3], first)
        self.assertEqual(data[3:0x40000], bytes(0x40000 - 3))
        self.assertEqual(data[0x40000:], image)
        for bl1, fip in [(b"", image), (first, b""), (bytes(0x40001), image)]:
            with self.assertRaises(ValueError):
                qf.flash(bl1, fip)

    def test_offline_never_fetches_or_accepts_an_unverified_image(self):
        with tempfile.TemporaryDirectory() as name, patch.object(qf.subprocess, "run") as run:
            cache = Path(name)
            with self.assertRaisesRegex(ValueError, "Missing"):
                qf.edk2(cache, True)
            (cache / qf.RPM).write_bytes(b"wrong")
            with self.assertRaisesRegex(ValueError, "Unexpected"):
                qf.edk2(cache, True)
            firmware = cache / qf.EFI
            firmware.write_bytes(b"verified")
            with patch.object(qf, "EFI_SIZE", 8), patch.object(
                    qf, "EFI_SHA", hashlib.sha256(b"verified").hexdigest()):
                self.assertEqual(qf.edk2(cache, True), firmware)
                firmware.write_bytes(b"changed!")
                with self.assertRaisesRegex(ValueError, "Unexpected"):
                    qf.edk2(cache, True)
            run.assert_not_called()
