"""Check isolation and failure handling without a VM or FUSE."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class ResumeSuite(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="resume suite ")
        self.addCleanup(temp.cleanup)
        self.root = root = Path(temp.name)
        self.script = root / "test-resume.sh"
        shutil.copy(Path(__file__).resolve().parents[1] / "scripts" / self.script.name, self.script)
        self.disk = root / "build/aarch64/minimal/harddrive.img"
        self.disk.parent.mkdir(parents=True)
        self.disk.write_bytes(b"disk")
        for name in ("efi", "el3"):
            (root / name).write_text(name)
        self.output = root / "results"
        self.stub("check-image.py", 'printf probe > "$6"')
        self.stub("test-redox-qemu.py", """
set -eu
test "$1" = --image && test "$3" = --firmware
case "$8" in
    */usb*|*/polling) test "$(cat "$4")" = el3; test "$(cat "$2")" = disk ;;
    */freeze) test "$(cat "$4")" = efi; test "$(cat "$2")" = disk ;;
    *) test "$(cat "$4")" = efi; test "$(cat "$2")" = probe ;;
esac
echo ok
""")

    def stub(self, name, body):
        path = self.root / name
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o755)

    def suite(self):
        result = subprocess.run([self.script, self.root, "efi", "el3", self.output],
                                cwd=self.root, capture_output=True)
        self.assertEqual(self.disk.read_bytes(), b"disk")
        self.assertFalse(list(self.output.glob("probes.*")))
        return result

    def test_firmware_selection_and_new_output_only(self):
        result = self.suite()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(list(self.output.glob("*.log"))), 10)
        self.assertNotEqual(self.suite().returncode, 0)

    def test_continue_after_guest_failure(self):
        self.stub("test-redox-qemu.py", 'case "$8" in */park) exit 1;; esac')
        result = self.suite()
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"park failed", result.stdout)
        self.assertIn(b"polling passed", result.stdout)

    def test_cleanup_after_failed_copy(self):
        self.stub("check-image.py", 'touch "$6"; exit 2')
        self.assertEqual(self.suite().returncode, 2)
        self.assertFalse(list(self.output.glob("*.log")))
