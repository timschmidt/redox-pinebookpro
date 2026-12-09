#!/usr/bin/env python3
"""Exercise the real automated runner through an emulated UART/U-Boot peer."""
import importlib.util
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import tempfile
import termios
import time
import unittest

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location("pbp_runner", ROOT / "scripts/pinebookpro-test.py")
RUNNER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RUNNER)


class RunnerTests(unittest.TestCase):
    def exercise_uart(self, fail_load=False, fail_command=False):
        master, slave = os.openpty()
        device = os.ttyname(slave)
        original = termios.tcgetattr(slave)
        os.close(slave)
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
            temporary = Path(temporary)
            image = temporary / "test.img"
            image.write_bytes(b"test image identity")
            output = temporary / "run"
            process = subprocess.Popen(
                [sys.executable, str(ROOT / "scripts/pinebookpro-test.py"),
                 "--serial", device, "--image", str(image), "--output", str(output),
                 "--boot-timeout", "5"],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            )
            commands = []
            baud_pending = False
            phase = "uboot"
            pending = bytearray()
            query_seen = False
            deadline = time.monotonic() + 15
            try:
                while not (output / "status.json").exists():
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.01)
                os.write(master, b"U-Boot 2021.10-2\r\nModel: Pine64 Pinebook Pro\r\nHit any key to stop autoboot: 3 ")
                while process.poll() is None:
                    self.assertLess(time.monotonic(), deadline,
                                    f"phase={phase}, commands={commands}, pending={pending!r}, "
                                    f"status={(output / 'status.json').read_text()}")
                    if not select.select([master], [], [], 0.05)[0]:
                        continue
                    try:
                        data = os.read(master, 65536)
                    except OSError:
                        break
                    pending.extend(data)
                    if b"\x1b[24;1R" in pending:
                        query_seen = True
                        pending = pending.replace(b"\x1b[24;1R", b"")
                    while b"\r" in pending:
                        line, _, remainder = pending.partition(b"\r")
                        pending = bytearray(remainder)
                        command = line.decode()
                        if phase == "uboot":
                            if not command:
                                if baud_pending:
                                    with open(device, "rb", buffering=0) as port:
                                        self.assertEqual(termios.tcgetattr(port.fileno())[4], termios.B115200)
                                    baud_pending = False
                                os.write(master, b"\r\n=> ")
                                continue
                            commands.append(command)
                            if command.startswith("setenv baudrate"):
                                os.write(master, b"## Switch baudrate to 115200 bps and press ENTER ...\r\n")
                                baud_pending = True
                            elif command.startswith("mmc dev"):
                                os.write(master, command.encode() + b"\r\nmmc1 is current device\r\n=> ")
                            elif command.startswith("fatload"):
                                if fail_load:
                                    os.write(master, b"** Unable to read file **\r\n=> ")
                                else:
                                    os.write(master, b"174080 bytes read in 20 ms\r\n=> ")
                            elif command.startswith("bootefi"):
                                os.write(master, b"Redox OS Bootloader\r\nPress e to edit boot environment\r\n")
                                phase = "menu"
                            else:
                                os.write(master, command.encode() + b"\r\n=> ")
                        elif phase == "menu":
                            self.assertEqual(command, "")
                            os.write(master, b"live: 509/509 MiB\r\nR2: EL1 page tables active\r\n\x1b[6nredox login:")
                            phase = "login"
                        elif phase == "login":
                            self.assertEqual(command, "root")
                            os.write(master, b"\r\npassword:")
                            phase = "password"
                        elif phase == "password":
                            self.assertEqual(command, "password")
                            os.write(master, b"\r\nWelcome\r\n\x1b[1mroot:~# ")
                            phase = "command"
                        elif phase == "command":
                            self.assertIn("ls && uname -a && sleep 2", command)
                            if fail_command:
                                os.write(master, b"UNHANDLED EXCEPTION, PID 36, NAME /usr/bin/uname, CONTEXT 42\r\n")
                            else:
                                time.sleep(2.05)
                                os.write(master, b"Redox redox 0.5.12 aarch64\r\nPBP_HW_OK\r\n")
                            phase = "done"
                process.wait(timeout=3)
                report = json.loads((output / "result.json").read_text())
                self.assertEqual(report["status"], "failed" if fail_load or fail_command else "passed")
                self.assertFalse(report["persistent_firmware_changes"])
                self.assertNotIn("saveenv", commands)
                if fail_load:
                    self.assertFalse(any(command.startswith("bootefi") for command in commands))
                elif not fail_command:
                    self.assertTrue(query_seen)
                    self.assertTrue(report["ls_uname_sleep_verified"])
                    self.assertEqual(report["runtime_baud"], 115200)
                    self.assertIn("fdt set /chosen stdout-path serial2:115200n8", commands)
                    self.assertIn(b"PBP_HW_OK", (output / "serial.log").read_bytes())
                with open(device, "rb", buffering=0) as port:
                    self.assertEqual(termios.tcgetattr(port.fileno()), original)
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                process.stdout.close()
                process.stderr.close()
                os.close(master)

    def test_full_automated_boot_login_and_timed_command(self):
        self.exercise_uart()

    def test_fatload_failure_aborts_before_boot(self):
        self.exercise_uart(fail_load=True)

    def test_userspace_fault_is_reported_as_failure(self):
        self.exercise_uart(fail_command=True)

    def test_image_write_readback_checks_entire_payload(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
            image = Path(temporary) / "image"
            image.write_bytes(bytes(range(256)) * 4096)
            target = Path(temporary) / "target"
            with target.open("w+b", buffering=0) as stream:
                self.assertEqual(RUNNER.write_verify(image, stream.fileno()), RUNNER.digest(image))
            self.assertEqual(target.read_bytes(), image.read_bytes())

    def test_flash_refuses_a_regular_file_target_without_modifying_it(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
            target = Path(temporary) / "target"
            target.write_bytes(b"preserve this")
            with self.assertRaisesRegex(RuntimeError, "confirmed spare"):
                RUNNER.flash_spare(target, target)
            self.assertEqual(target.read_bytes(), b"preserve this")

    def test_takeover_stops_only_the_capture_for_this_pty(self):
        master, slave = os.openpty()
        device = os.ttyname(slave)
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
            process = subprocess.Popen(
                [sys.executable, str(ROOT / "scripts/capture-serial.py"), device,
                 "1500000", str(Path(temporary) / "serial.log")],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            try:
                self.assertTrue(select.select([process.stderr], [], [], 5)[0])
                self.assertIn(b"Capturing", process.stderr.readline())
                self.assertIn(process.pid, RUNNER.stop_previous_captures(device))
                self.assertEqual(process.wait(timeout=3), 0)
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                process.stdin.close()
                process.stdout.close()
                process.stderr.close()
                os.close(master)
                os.close(slave)

    def test_watch_rearms_after_timeout_and_handles_adapter_reconnect(self):
        master, slave = os.openpty()
        original = termios.tcgetattr(slave)
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
            temporary = Path(temporary)
            image = temporary / "image"
            image.write_bytes(b"image identity")
            device = temporary / "adapter"
            output = temporary / "runs"
            process = subprocess.Popen(
                [sys.executable, str(ROOT / "scripts/pinebookpro-test.py"), "--watch",
                 "--serial", str(device), "--image", str(image), "--output", str(output),
                 "--boot-timeout", "0.2"],
                stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, start_new_session=True)
            try:
                time.sleep(0.15)
                self.assertEqual(list(output.glob("*/result.json")), [])
                device.symlink_to(os.ttyname(slave))
                deadline = time.monotonic() + 8
                while len(results := list(output.glob("*/result.json"))) < 2:
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.05)
                for result in results:
                    report = json.loads(result.read_text())
                    self.assertEqual(report["status"], "failed")
                    self.assertIn("waiting-for-power-on", report["error"])
                device.unlink()
                time.sleep(0.7)
                previous = len(list(output.glob("*/result.json")))
                time.sleep(0.7)
                self.assertEqual(len(list(output.glob("*/result.json"))), previous)
                device.symlink_to(os.ttyname(slave))
                while len(list(output.glob("*/result.json"))) <= previous:
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.05)
                os.killpg(process.pid, signal.SIGINT)
                self.assertEqual(process.wait(timeout=5), 0)
                self.assertEqual(termios.tcgetattr(slave), original)
            finally:
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
                process.stderr.close()
                os.close(master)
                os.close(slave)


if __name__ == "__main__":
    unittest.main()
