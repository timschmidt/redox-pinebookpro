"""Verify that desktop acceptance needs actual user input and a working session."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from orbital_probe import DesktopProbe, failures


RESULT = b"""USB HID driver: "QEMU USB Keyboard"
USB HID driver: "QEMU USB Mouse"
60    1000  1000  UB    #1  3F  11.0 MB 8.07 MB /usr/bin/launcher
62    1000  1000  UB    #1  3F  11.0 MB 8.07 MB /usr/bin/orbterm
drwxr-xr-x 1 user user 0 Dec 29 12:22 /tmp/pbp01234567
"""


class OrbitalProbe(unittest.TestCase):
    def test_requires_devices_user_and_typed_command(self):
        path = "/tmp/pbp01234567"
        self.assertEqual(failures(RESULT, path), [])
        for line in RESULT.splitlines():
            with self.subTest(line=line):
                self.assertTrue(failures(RESULT.replace(line, b""), path))
        for old, new in [(b"1000", b"0"), (b"user user", b"root root"),
                         (b"drwx", b"-rwx"), (b"01234567", b"001234567")]:
            with self.subTest(new=new):
                self.assertTrue(failures(RESULT.replace(old, new), path))
        for fault in (b"Lost event TRB type 32", b"cannot set the keyboard LEDs"):
            self.assertTrue(failures(RESULT + fault, path))

    def test_protocol_waits_for_login_and_wraps_keyboard_ring(self):
        with tempfile.TemporaryDirectory() as tmp:
            stream = Mock()
            stream.readline.side_effect = iter([b'{"QMP": {}}', b'{"event": "RESET"}']
                                              + [b'{"return": {}}'] * 240)
            probe = DesktopProbe(stream, Path(tmp))
            probe.terminal_target = Mock(side_effect=[False, True])
            commands = []
            frames = iter([b"\x00\x00\x00", b"\x2c\x63\x8d"] * 2)

            def emulate(data):
                cmd = json.loads(data)
                commands.append(cmd)
                if cmd["execute"] == "screendump":
                    Path(cmd["arguments"]["filename"]).write_bytes(
                        b"P6\n4 4\n255\n" + next(frames) * 16)

            stream.write.side_effect = emulate
            # Drive the generator without waiting for the guest.
            list(probe.todo)
            self.assertEqual([cmd["execute"] for cmd in commands[:3]],
                             ["qmp_capabilities", "screendump", "screendump"])
            keys = [cmd["arguments"]["keys"][0]["data"]
                    for cmd in commands if cmd["execute"] == "send-key"]
            self.assertEqual(keys[0], "ret")
            self.assertGreater(len(keys[1:-1]) * 2, 256)
            self.assertEqual("".join(keys[1:-1]).replace("spc", " ").replace("slash", "/"),
                             "mkdir " + probe.directory)
            self.assertEqual(keys[-1], "ret")
            clicks = [ev["data"]["down"] for cmd in commands
                      for ev in cmd["arguments"].get("events", []) if ev["type"] == "btn"]
            self.assertEqual(clicks, [True, False])
            self.assertIn(probe.prefix.encode(), probe.verification_command())
            self.assertNotIn(b"mkdir", probe.verification_command())
            self.assertEqual({f.name for f in Path(tmp).iterdir()},
                             {"login.ppm", "desktop.ppm", "terminal.ppm"})

    def test_pointer_must_be_over_the_terminal(self):
        with tempfile.TemporaryDirectory() as tmp:
            probe = DesktopProbe(Mock(), Path(tmp))
            probe.frame = Mock(return_value=(160, 100))
            image = Path(tmp) / "pointer.ppm"
            for x, inside in [(2, False), (72, True), (120, False)]:
                with self.subTest(x=x):
                    pixels = bytearray(160 * 100 * 3)
                    for row in range(2, 8):
                        start = (160 * (76 + row) + x + 1) * 3
                        pixels[start:start + 3 * row] = bytes([255] * 3 * row)
                    image.write_bytes(b"P6\n160 100\n255\n" + pixels)
                    self.assertEqual(probe.terminal_target(1), inside)
            image.write_bytes(b"P6\n160 100\n255\n")
            with self.assertRaisesRegex(ValueError, "Incomplete"):
                probe.terminal_target(1)

    def test_replacement_happens_while_shift_is_down(self):
        probe = DesktopProbe(Mock(), None, hotplug=True)
        probe.request = Mock()
        probe.keyboards = 1
        steps = probe.replace_keyboard()
        for _ in range(5):
            next(steps)
        calls = probe.request.call_args_list
        self.assertEqual([c.args[0] for c in calls],
                         ["input-send-event", "send-key", "device_del", "device_add"])
        shift = calls[0].kwargs["events"][0]["data"]
        self.assertTrue(shift["down"])
        self.assertEqual(shift["key"]["data"], "shift")
        self.assertEqual(calls[1].kwargs["keys"][0]["data"], "z")
        self.assertIn("Z", probe.directory)
        probe.keyboards = 2
        self.assertEqual(list(steps), [1])

    def test_qmp_error_is_fatal(self):
        stream = Mock()
        stream.readline.return_value = b'{"error":{"desc":"no display"}}'
        with self.assertRaisesRegex(ValueError, "no display"):
            DesktopProbe(stream, None).request("screendump")
