"""Require independent evidence for every active USB host across wake."""
from contextlib import ExitStack
from pathlib import Path
import hashlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from usb_host_probe import INITIAL, LOCKED, OFF, ON, READ, RETURN, UsbHosts, settings, usb_image


REPORTS = [(INITIAL, ON, OFF, ON), (LOCKED, OFF, ON, OFF), (INITIAL, ON, OFF)]


class UsbCycles(unittest.TestCase):
    def setUp(self):
        self.usb = UsbHosts(Mock(), (2, 3), 2, b"count && ", b"suspend && ")
        self.usb.negotiate = Mock()
        self.usb.key = Mock()
        self.usb.marker = b"unique-media"

    def enumeration(self, generation):
        log = b""
        for host in ("02.0_ohci", "03.0_ehci"):
            name = f"usb.pci-0000-00-{host}: "
            if generation:
                log += f"{name}host controller restored for resume {generation}\n".encode()
            log += f"{name}completion interrupt in generation {generation}\n".encode()
        log += (b"USB HID driver spawned with scheme `usb.pci-0000-00-02.0_ohci`\n"
                b"USB SCSI driver spawned with scheme `usb.pci-0000-00-03.0_ehci`\n"
                b"SCSI initialized\n" + REPORTS[generation][0] + b"\n")
        if generation:
            log += b"\nPBP_AWAKE\n"
        return log

    def test_spawn_failure_does_not_wait_for_keyboard_or_disk(self):
        for name, prefix, generation in (
            ("usbhidd", b"cannot start /usr/lib/drivers/", 0),
            ("usbscsid", b"port 2: failed to spawn ", 1),
        ):
            with self.subTest(name=name):
                log = RETURN * generation + prefix + name.encode() + b" on port 5: File exists"
                with self.assertRaisesRegex(ValueError, f"{name} in USB generation {generation}"):
                    self.usb.service(log, self.fail)
                self.usb.negotiate.assert_not_called()

    def test_read_only_disk_and_temporary_lifetime(self):
        with tempfile.TemporaryDirectory(prefix="test,usb") as tmp:
            with ExitStack() as channels:
                devices = self.usb.devices(channels, tmp)
                self.assertIn("usb-kbd,bus=oh.0,port=1", devices)
                drive = devices[devices.index("-drive") + 1]
                self.assertIn("readonly=on", drive)
                self.assertIn("test,,usb", drive)
                disk = Path(drive.split("file=")[1].replace(",,", ","))
                with disk.open("rb") as f:
                    sector = f.read(512)
                    self.assertEqual(len(sector), 512)
                    self.assertTrue(sector.endswith(b"\nunique-media\n"))
                    self.assertEqual(f.read(512), bytes(512))
            self.assertFalse(disk.exists())

    def test_xhci_requires_superspeed_and_fresh_children_after_each_reset(self):
        host = UsbHosts(Mock(), (4,), 2, b"count && ", b"suspend && ")
        host.phase = "done"
        host.marker = b"unique-media"
        name = b"usb.pci-0000-00-04.0_xhci"
        with tempfile.TemporaryDirectory() as tmp, ExitStack() as channels:
            devices = host.devices(channels, tmp)
            self.assertIn("qemu-xhci,id=xhc,addr=0x4", devices)
            self.assertIn("usb-kbd,bus=xhc.0,port=1", devices)
            self.assertIn("usb-storage,bus=xhc.0,port=2,drive=usbtest,removable=off", devices)
        speed = name + b": port 2 speed ID 4\n"
        attach = (speed + b"USB SCSI driver spawned with scheme `" + name + b"`, port 2, protocol 80\n"
                  b"USB HID driver spawned with scheme `" + name + b"`, port 5, interface 0\n"
                  b"SCSI initialized\n")
        cycles = [attach + b"\n".join(leds) + b"\n" + host.marker + READ for leds in REPORTS]
        irq = name + b": completion interrupt in generation "
        log = irq + b"0\n" + cycles[0]
        polled = name + b": polling event ring\n" + cycles[0]
        for n in (b"1", b"2"):
            restored = RETURN + b"\n" + name + b": host controller restored for resume " + n + b"\n"
            log += restored + irq + n + b"\n" + cycles[int(n)]
            polled += restored + cycles[int(n)]
        self.assertTrue(host.verified(log))
        self.assertFalse(host.verified(polled))
        self.assertFalse(host.verified(log.replace(irq + b"1", irq + b"0")))
        for before, after in ((speed, b""), (speed, speed * 2), (b"ID 4", b"ID 3"),
                              (b"port 5,", b"port 6,"), (b"port 2,", b"port 1,"),
                              (b"USB HID", b"USB"), (b"USB SCSI", b"USB"), (b"resume 2", b"resume 1")):
            with self.subTest(event=before):
                self.assertFalse(host.verified(log.replace(before, after, 1)))

        host.polling = True
        self.assertTrue(host.verified(polled))
        self.assertFalse(host.verified(log))
        self.assertFalse(host.verified(polled.replace(b"polling event ring", b"")))
        self.assertFalse(host.verified(polled + name + b": using PCI interrupt (phandle 3, [0, 4, 4])\n"))
        self.assertEqual(settings(False), b"DRIVER_USBHID_LOG_LEVEL=debug\n")
        self.assertEqual(settings(True), settings(False) + b"DRIVER_DISABLE=xhcid-irq\n")

    @unittest.skipUnless(all(shutil.which(p) for p in ("sfdisk", "mdir", "mmd", "mcopy", "mformat")),
                         "requires sfdisk and mtools")
    def test_usb_settings_live_only_in_the_temporary_copy(self):
        from board_image import fat
        with tempfile.TemporaryDirectory(prefix="test,usb") as tmp:
            source = Path(tmp) / "source.img"
            with source.open("xb") as image:
                image.truncate(16 << 20)
            subprocess.run(["sfdisk", "--quiet", "--no-reread", "--no-tell-kernel", source],
                           input=b"label: gpt\nstart=2048, size=8192, name=EFI\n"
                                 b"start=10240, size=16384, name=REDOX\n", check=True)
            esp = f"{source}@@1048576"
            fat(esp, "mformat", "-T", "8192", "::")
            fat(esp, "mmd", "::/EFI")
            source.chmod(0o444)
            original = hashlib.sha256(source.read_bytes()).digest()
            for polling in (True, False):
                with usb_image(source, Path(tmp), polling) as copy:
                    self.assertNotEqual(source.stat().st_ino, copy.stat().st_ino)
                    self.assertEqual(fat(f"{copy}@@1048576", "mcopy", "::/redox/env", "-"), settings(polling))
                    with self.assertRaisesRegex(ValueError, "existing"):
                        with usb_image(copy, Path(tmp)) as second:
                            self.fail(str(second))
                self.assertFalse(copy.exists())
            self.assertEqual(hashlib.sha256(source.read_bytes()).digest(), original)
            self.assertEqual(list(Path(tmp).iterdir()), [source])

    def test_shared_irq_needs_all_owners(self):
        def event(owner):
            return (f"2026-12-29 [@pcid_interface::driver_interface INFO] {owner}: "
                    "using PCI interrupt (phandle 32775, [0, 4, 4])\n").encode()

        owners = ("nvmed", "usb.pci-0000-00-02.0_ohci", "usb.pci-0000-00-03.0_ehci")
        log = b"".join(map(event, owners))
        self.assertEqual(self.usb.shared_irq(log), 36)
        xhci = UsbHosts(Mock(), (1,), 2, b"", b"")
        self.assertEqual(xhci.shared_irq(event("nvmed") + event(xhci.storage)), 36)
        self.assertIsNone(xhci.shared_irq(log))
        for name in owners:
            line = event(name)
            for replacement in (b"", line * 2, line.replace(b"32775", b"32776"),
                                line.replace(b"[0, 4", b"[0, 3"),
                                line.replace(b"4]", b"1]"), line.replace(b"[0", b"[1")):
                with self.subTest(name=name, route=replacement):
                    self.assertIsNone(self.usb.shared_irq(log.replace(line, replacement)))

    def test_one_missing_irq_or_a_reused_marker_fails_the_whole_boot(self):
        self.usb.phase = "done"
        cycles = [self.enumeration(i) + b"\n".join(leds[1:]) + b"\nunique-media" + READ
                  for i, leds in enumerate(REPORTS)]
        log = RETURN.join(cycles)
        self.assertTrue(self.usb.verified(log))
        for event in (INITIAL, LOCKED, ON, OFF, b"unique-media", READ, b"SCSI initialized",
                      b"02.0_ohci: completion", b"03.0_ehci: completion",
                      b"02.0_ohci: host controller", b"03.0_ehci: host controller",
                      b"generation 1", b"resume 2"):
            with self.subTest(event=event):
                self.assertFalse(self.usb.verified(log.replace(event, b"X", 1)))
        self.assertFalse(self.usb.verified(log + b"unique-media"))
        self.assertFalse(self.usb.verified(log.replace(OFF, ON)))
        self.assertFalse(self.usb.verified(log.replace(LOCKED, INITIAL)))
        self.assertFalse(self.usb.verified(log + RETURN))
        self.assertFalse(self.usb.verified(log.replace(b"02.0_ohci", b"03.0_ehci")))
        self.assertFalse(self.usb.verified(log.replace(b"resume 2\n", b"resume 20\n")))

    @patch("usb_host_probe.time.monotonic")
    def test_key_round_trip_and_sector_read_precede_each_suspend(self, clock):
        clock.side_effect = iter(range(100))
        commands = []
        send = commands.append
        log = b""
        for generation in range(3):
            if generation:
                log += RETURN + b"\n"
            log += self.enumeration(generation)
            base = self.usb.key.call_count
            for step, transition in enumerate(REPORTS[generation][1:], 1):
                self.assertFalse(self.usb.service(log, send))
                self.assertFalse(self.usb.service(log, send))
                self.assertEqual(self.usb.key.call_count, base + step)
                log += transition + b"\n"
            self.assertFalse(self.usb.service(log, send))
            self.assertIn(b"dd if=/scheme/disk.usb-usb.pci-0000-00-03.0_ehci+1-scsi/0", commands[-1])
            self.assertNotIn(self.usb.marker, commands[-1])
            log += self.usb.marker + READ
            self.assertEqual(self.usb.service(log, send), generation == 2)
            self.assertFalse(self.usb.service(log, send))
        self.assertEqual([c for c in commands if b"suspend" in c],
                         [b"count && suspend\r", b"suspend\r"])
        self.assertTrue(self.usb.verified(log))

    def test_xhci_report_error_before_resume_is_not_lost(self):
        xhci = UsbHosts(Mock(), (1,), 2, b"", b"")
        xhci.phase = "resume"
        send = Mock()
        with self.assertRaisesRegex(ValueError, "HID report stream"):
            xhci.service(b"Error: failed to get report\n" + RETURN, send)
        send.assert_not_called()

    def test_stale_lock_snapshot_stops_before_sending_a_key(self):
        self.usb.phase = "resume"
        send = Mock()
        with self.assertRaisesRegex(ValueError, "Caps Lock state lost"):
            self.usb.service(RETURN + self.enumeration(1).replace(LOCKED, INITIAL), send)
        self.usb.key.assert_not_called()
        send.assert_not_called()

    def test_never_send_suspend_on_a_failed_device_or_unverified_read(self):
        send = Mock()
        self.usb.phase = "sector"
        for log in (b"controller offline after resume", b"cannot set the keyboard LEDs",
                    b"wrong media" + READ, RETURN):
            with self.assertRaises(ValueError):
                self.usb.service(log, send)
        send.assert_not_called()
