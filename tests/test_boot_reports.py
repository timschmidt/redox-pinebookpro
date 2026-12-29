"""Regression tests for checks that run after an image has been assembled."""
from pathlib import Path
import runpy
import unittest

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
boot_panics = runpy.run_path(str(SCRIPTS / "test-redox-qemu.py"))["boot_panics"]
selected_packages = runpy.run_path(str(SCRIPTS / "record-images.py"))["selected_packages"]


class BootReports(unittest.TestCase):
    def test_shell_success_does_not_erase_daemon_failure(self):
        panic = b"thread 'main' (1) panicked at src/bin/profiled.rs:131:39:"
        self.assertEqual(boot_panics(panic + b"\r\nPBP_SHELL_OK\r\n"), [panic.decode()])
        self.assertEqual(boot_panics(b"Found no CPUs with profiling enabled, exiting\r\n"), [])

    def test_installer_selection(self):
        log = """redox_installer --config-name=minimal --repo-binary
  + bootloader
Commit done.
  + base
  + kernel
  + relibc
  + bootloader
  + libstdcxx
Commit done.
mv build/aarch64/minimal/harddrive.img.partial build/aarch64/minimal/harddrive.img
"""
        self.assertEqual(selected_packages(log, "minimal"),
                         {"base", "bootloader", "kernel", "relibc", "libstdcxx"})
        with self.assertRaises(ValueError):
            selected_packages(log, "full")
        with self.assertRaises(ValueError):
            selected_packages(log.split("mv ")[0], "minimal")
        with self.assertRaises(ValueError):
            selected_packages(log.replace("  + base", ""), "minimal")
