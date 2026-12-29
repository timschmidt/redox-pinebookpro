"""Exercise the physical-board logger using disposable Linux pseudo terminals."""
import importlib.util
import io
import os
from pathlib import Path
import pty
import runpy
import select
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
import board_serial as console


def wait_for(test, timeout=5):
    deadline = time.monotonic() + timeout
    while not test():
        if time.monotonic() >= deadline:
            raise AssertionError("Timed out waiting for test console")
        time.sleep(0.025)


@unittest.skipUnless(sys.platform == "linux" and importlib.util.find_spec("serial"),
                     "Linux and PySerial required")
class SerialLogger(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.home = Path(work.name)
        self.state = self.home / ".cache/pbp-serial"
        self.state.mkdir(parents=True)
        self.enterContext(patch.object(console, "STATE", self.state))
        self.environment = dict(os.environ, HOME=work.name)
        self.device = self.home / "uart-by-id"
        self.log = self.state / "serial.log"

    def connect(self):
        master, slave = pty.openpty()
        self.device.symlink_to(os.ttyname(slave))
        os.close(slave)
        return master

    def start(self, *options):
        result = subprocess.run([SCRIPTS / "serial-daemon-restart.sh", *options],
                                env=self.environment, capture_output=True, text=True, timeout=8)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.addCleanup(console.stop)
        return int(console.saved("daemon.pid", "0"))

    def test_replug_keeps_baud_and_drops_partial_commands(self):
        old = self.connect()
        try:
            pid = self.start("1500000", "--port", self.device)
            self.assertEqual(console.port(), str(self.device))
            os.write(old, b"hello\r\n")
            wait_for(lambda: b"hello\r\n" in self.log.read_bytes())
            console.send(b"\0BAU")
            time.sleep(0.05)
            console.send(b"D 115200\necho one\r")
            self.assertTrue(select.select([old], [], [], 3)[0])
            self.assertEqual(os.read(old, 100), b"echo one\r")
            self.assertEqual(console.saved("baud", ""), "115200")
            console.send(b"\0BAUD ")
            self.device.unlink()
        finally:
            os.close(old)
        wait_for(lambda: b"disconnected" in self.log.read_bytes())
        with self.assertRaises(OSError):
            console.send(b"should never be sent")
        new = self.connect()
        try:
            wait_for(lambda: b"reconnected" in self.log.read_bytes())
            self.assertEqual(console.saved("daemon.pid", ""), str(pid))
            self.assertEqual(console.saved("baud", ""), "115200")
            console.send(b"echo two\r")
            self.assertTrue(select.select([new], [], [], 3)[0])
            self.assertEqual(os.read(new, 100), b"echo two\r")
            os.write(new, b"back\n")
            wait_for(lambda: b"back\n" in self.log.read_bytes())
            self.assertNotEqual(self.start(), pid)
            self.assertEqual(console.port(), str(self.device))
            self.assertIn(b"hello\r\n", self.log.read_bytes())
        finally:
            os.close(new)

    def test_unplug_after_write_during_tty_drain_is_a_disconnect(self):
        import serial
        driver = runpy.run_path(str(SCRIPTS / "serial-daemon.py"))
        master = self.connect()
        with serial.Serial(self.device.as_posix(), timeout=0) as port:
            write = port.write

            def unplug(data):
                n = write(data)
                os.close(master)
                return n

            with patch.object(port, "write", unplug):
                with self.assertRaisesRegex(serial.SerialException, "UART write failed"):
                    driver["transmit"](port, b"echo hello\r", io.BytesIO(), None)

    def test_failed_baud_change_keeps_last_confirmed_rate(self):
        import argparse
        import serial
        import termios
        driver = runpy.run_path(str(SCRIPTS / "serial-daemon.py"))
        args = argparse.Namespace(log=self.log, baud=1500000)
        master = self.connect()
        self.addCleanup(os.close, master)
        with serial.Serial(self.device.as_posix(), args.baud, timeout=0) as port:
            with patch.object(port, "_reconfigure_port", side_effect=termios.error(5, "unplug")):
                with self.assertRaisesRegex(serial.SerialException, "UART speed change failed"):
                    driver["transmit"](port, b"\0BAUD 115200\n", io.BytesIO(), args)
        self.assertEqual(args.baud, 1500000)
        self.assertFalse((self.state / "baud").exists())

    def test_unrelated_pid_and_absent_device(self):
        (self.state / "daemon.pid").write_text(str(os.getpid()))
        with patch("signal.pidfd_send_signal") as signal:
            console.stop()
            signal.assert_not_called()
            with self.assertRaises(ValueError):
                console.restart(1500000, str(self.device))
            signal.assert_not_called()

    def test_loader_requires_the_receiver_on_the_selected_port(self):
        ready = runpy.run_path(str(SCRIPTS / "pbp-loady.py"))["receiver_ready"]
        self.assertTrue(ready(b"## Ready for binary (ymodem) download\r\nC"))
        self.assertTrue(ready(b"CCC"))
        for raw in (b"", b"\r\n", b"CRC", b"error\r\n=> ", b"CANCEL"):
            self.assertFalse(ready(raw))

    def test_no_output_to_regular_files_or_oversized_fifo_commands(self):
        fifo = self.state / "in.fifo"
        fifo.write_text("original")
        with self.assertRaises(ValueError):
            console.send(b"line\r")
        self.assertEqual(fifo.read_text(), "original")
        fifo.unlink()
        os.mkfifo(fifo)
        fd = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
        try:
            with self.assertRaises(ValueError):
                console.send(bytes(os.fpathconf(fd, "PC_PIPE_BUF") + 1))
            self.assertEqual(os.read(fd, 1), b"")
        finally:
            os.close(fd)
