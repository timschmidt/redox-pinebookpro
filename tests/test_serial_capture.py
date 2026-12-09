#!/usr/bin/env python3
"""Exercise the actual serial capture against a PTY, including output stalls."""
import fcntl
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import termios
import time
import unittest

ROOT = Path(__file__).resolve().parent.parent


class CaptureTests(unittest.TestCase):
    def test_raw_log_and_input_survive_blocked_terminal_output(self):
        master, slave = os.openpty()
        path = os.ttyname(slave)
        original = termios.tcgetattr(slave)
        os.close(slave)
        os.set_blocking(master, False)
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
            log = Path(temporary) / "serial.log"
            log.write_bytes(b"prior\n")
            process = subprocess.Popen(
                [sys.executable, str(ROOT / "scripts/capture-serial.py"), path, "1500000", str(log)],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            )
            try:
                # The readiness banner is sent after port configuration.
                self.assertTrue(select.select([process.stderr], [], [], 5)[0])
                self.assertIn(b"Capturing", process.stderr.readline())
                with open(path, "rb", buffering=0) as serial:
                    self.assertEqual(termios.tcgetattr(serial.fileno())[4:6],
                                     [termios.B1500000, termios.B1500000])
                payload = bytes(range(256)) * 2048
                offset = 0
                deadline = time.monotonic() + 10
                # Deliberately never read stdout: this fills its pipe. The
                # capture must still drain serial, write the entire raw log,
                # and process input and its local exit key.
                while offset < len(payload):
                    self.assertLess(time.monotonic(), deadline)
                    try:
                        offset += os.write(master, payload[offset:offset + 4096])
                    except BlockingIOError:
                        select.select([], [master], [], 0.05)
                while log.stat().st_size < len(payload) + 6 and time.monotonic() < deadline:
                    time.sleep(0.01)
                self.assertEqual(log.read_bytes(), b"prior\n" + payload)
                process.stdin.write(b"input-test\r")
                process.stdin.flush()
                self.assertTrue(select.select([master], [], [], 3)[0])
                self.assertEqual(os.read(master, 4096), b"input-test\r")
                process.stdin.write(b"\x1d")
                process.stdin.flush()
                self.assertEqual(process.wait(timeout=3), 0)
                self.assertRegex(process.stderr.read(), rb"display dropped [1-9][0-9]* bytes")
                with open(path, "rb", buffering=0) as serial:
                    self.assertEqual(termios.tcgetattr(serial.fileno()), original)
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                process.stdin.close()
                process.stdout.close()
                process.stderr.close()
                os.close(master)

    def test_refuses_port_locked_by_another_capture(self):
        master, slave = os.openpty()
        original = termios.tcgetattr(slave)
        try:
            fcntl.flock(slave, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with tempfile.TemporaryDirectory(dir=ROOT / ".build") as temporary:
                result = subprocess.run(
                    [sys.executable, str(ROOT / "scripts/capture-serial.py"),
                     os.ttyname(slave), "1500000", str(Path(temporary) / "log")],
                    capture_output=True, timeout=5,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b"serial port is locked", result.stderr)
                self.assertEqual(termios.tcgetattr(slave), original)
        finally:
            os.close(slave)
            os.close(master)


if __name__ == "__main__":
    unittest.main()
