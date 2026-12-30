"""Regression tests for checks that run after an image has been assembled."""
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import Mock

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
runner = runpy.run_path(str(SCRIPTS / "test-redox-qemu.py"))
boot_failures = runner["boot_failures"]
recorder = runpy.run_path(str(SCRIPTS / "record-images.py"))
image_check = runpy.run_path(str(SCRIPTS / "check-image.py"))
selected_packages = recorder["selected_packages"]


class BootReports(unittest.TestCase):
    def test_transmitter_check_requires_firmware_and_absent_board_guard_in_order(self):
        verified = runner["displayport_verified"]
        success = [b"RK3399 DPTX firmware 3.1 verified",
                   b"rk3399-dpd: open /scheme/power/displayport: No such device (os error 19)",
                   b"PBP_NO_DPTX", b"PBP_SHELL_OK"]
        def log(items):
            return b"\n" + b"\n".join(items) + b"\n"

        self.assertTrue(verified(log(success)))
        self.assertFalse(verified(log(success).replace(b"No such device", b"Permission denied")))
        for i in range(len(success)):
            self.assertFalse(verified(log(success[:i] + success[i + 1:])))
        self.assertFalse(verified(log(success[::-1])))
        self.assertFalse(verified(log(success + [b"firmware_version=00000301"])))
        self.assertFalse(verified(log(success + [b"UNHANDLED EXCEPTION"])))

    def test_auxiliary_firmware_is_checked_against_the_firmware_recipe(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = image_check["RecipeFiles"](root, "target", root / "scratch")
            for recipe in ("rk3399-dptx-firmware", "brcmfmac43456-firmware"):
                for name in image_check["FILES"][recipe]:
                    expected = root / "recipes/firmware" / recipe / "target/target/stage" / name
                    expected.parent.mkdir(parents=True, exist_ok=True)
                    expected.write_bytes(b"test")
                    self.assertEqual(files.file(recipe, name), expected)

    def test_split_package_uses_its_own_stage_in_the_parent_recipe(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = image_check["RecipeFiles"](root, "target-triple", root / "scratch")
            parent = root / "recipes/dev/llvm21/target/target-triple"
            runtime = parent / "stage.runtime/usr/bin/llvm-ar"
            runtime.parent.mkdir(parents=True)
            runtime.write_bytes(b"runtime")
            self.assertEqual(files.file("llvm21.runtime", "usr/bin/llvm-ar"), runtime)
            with self.assertRaisesRegex(ValueError, "missing"):
                files.file("llvm21", "usr/bin/llvm-ar")

    def test_compiler_probe_requires_execution_in_order(self):
        verified = runner["toolchain_verified"]
        markers = list(runner["TOOLCHAIN_MARKERS"])
        prefix = b"Redox\ndd if=/scheme/disk | bash\n"
        self.assertTrue(verified(prefix + b"\r\n".join(markers) + b"\n"))
        for index, marker in enumerate(markers):
            bad = markers.copy()
            bad[index] = b"echo " + marker
            self.assertFalse(verified(prefix + b"\n".join(bad)))
        self.assertFalse(verified(prefix + b"\n".join(markers[::-1])))
        self.assertFalse(verified(prefix + b"\n".join(markers + markers)))

    def test_compiler_probe_media_rounds_up_to_disk_blocks(self):
        for length in (1, 4095, 4096, 4097, 12345):
            script = b"#" * length
            raw, blocks = runner["toolchain_media"](script)
            self.assertEqual(len(raw), blocks * 4096)
            self.assertLess(len(raw) - length, 4096)
            self.assertEqual(raw.rstrip(b"\n"), script)

    def test_irq_probe_holds_gicv2_pin_until_guest_close(self):
        channel, send = Mock(), Mock()
        channel.readline.return_value = b"OK\n"
        probe = runner["IrqProbe"](channel, "2", 6)
        serial = b"\n"
        probe.service(serial + b"PBP_IRQ_ARM 22", send)
        self.assertEqual(probe.index, 0)
        for phase, number in probe.steps:
            serial += f"PBP_IRQ_{phase} {number}\n".encode()
            probe.service(serial, send)
            probe.service(serial, send)
        commands = [args.args[0] for args in channel.write.call_args_list]
        self.assertEqual(len(commands), 4 * len(probe.IDS))
        self.assertEqual(commands[-4:], [
            f"set_irq_in /machine/unattached/device[6] unnamed-gpio-in 255 {level}\n".encode()
            for level in (1, 0, 1, 0)])
        self.assertFalse(probe.verified(serial))
        serial += b"PBP_IRQ_OK\n"
        self.assertTrue(probe.verified(serial))
        self.assertFalse(probe.verified(serial.replace(b"LOW 287", b"LOW 31")))
        self.assertFalse(probe.verified(serial * 2))

    def test_irq_probe_detects_early_gicv3_deactivation(self):
        channel = Mock()
        channel.readline.side_effect = [b"OK 8", b"OK 0x80000000", b"OK 0", b"OK",
                                        b"OK 0x80000000", b"OK 0"]
        probe = runner["IrqProbe"](channel, "3", 6)
        serial = b"\nPBP_IRQ_ARM 223\n"
        probe.service(serial, None)
        channel.write.assert_called_with(b"writel 0x8000218 0x80000000\n")
        with self.assertRaisesRegex(ValueError, "active=True"):
            probe.service(serial + b"PBP_IRQ_HELD 223\n", None)
        self.assertFalse(probe.verified(serial))

    def test_package_inventory_requires_bounded_contiguous_unique_rows(self):
        inventory = runner["package_inventory"]
        serial = (b"1: echoed\nPBP_PACKAGES\n1: base\n2: kernel\n3: pkgutils\n"
                  b"4: relibc\n5: lib.dev\nPBP_PACKAGES_END\n6: unrelated\n")
        names = ["base", "kernel", "lib.dev", "pkgutils", "relibc"]
        self.assertEqual(inventory(serial), names)
        for invalid in (serial * 2, serial.split(b"PBP_PACKAGES_END")[0],
                        serial.replace(b"3: pkgutils", b"3: fake"),
                        serial.replace(b"2: kernel\n", b""),
                        serial.replace(b"lib.dev", b"kernel"),
                        serial.replace(b"3: ", b"2: ")):
            self.assertIsNone(inventory(invalid))
        compare = recorder["compare_inventory"]
        compare("minimal", set(names), names)
        for entries in (names[:-1], names + ["surprise"], names + ["relibc"]):
            with self.assertRaisesRegex(ValueError, "pkg list differs"):
                compare("minimal", set(names), entries)

    def test_shared_intx_needs_two_different_routes_to_the_same_line(self):
        peers = runner["shared_peers"]
        slots = dict(blk=5, gpu=1, net=2)
        disk = b"ACPI: PCI 0000:00:05.0 pin 1 uses GSI 36\n"
        gpu = b"ACPI: PCI 0000:00:01.0 pin 1 uses GSI 36\n"
        nic = b"ACPI: PCI 0000:00:02.0 pin 1 uses GSI 37\n"
        self.assertEqual(peers(gpu + nic + disk, 5, slots), ["gpu"])
        for invalid in (b"", disk * 2, disk + nic, gpu + nic,
                        disk + gpu + gpu.replace(b"36", b"37")):
            self.assertEqual(peers(invalid, 5, slots), [])

    def test_virtio_requires_each_interrupt_and_live_devices(self):
        verify = runner["virtio_failures"]
        slots = dict(blk=7, net=2, gpu=1)
        records = [f"virtio: PCI 0000:00:{slot:02x}.0 using INTx".encode()
                   for slot in slots.values()] + [
            b"virtio-blk: disk size: 1048576 sectors and block size of 512 bytes",
            b"virtio-net: device MAC is 52:54:00:12:34:56", b"dhcpd: eth0 configured",
            b"virtio-gpu: display 0 (1280x800px)"]
        serial = b"\n".join(records)
        self.assertFalse(verify(serial, slots))
        self.assertFalse(verify(b"", {}))
        for record in records:
            with self.subTest(record=record):
                self.assertTrue(verify(serial.replace(record, b"") * 2, slots))
        self.assertTrue(verify(serial.replace(b"1280x800", b"0x800"), slots))

    def test_acpi_route_is_for_the_disk(self):
        lookup = runner["acpi_disk_gsi"]
        other = b"ACPI: PCI 0000:00:01.0 pin 1 uses GSI 36\n"
        disk = b"ACPI: PCI 0000:00:07.0 pin 1 uses GSI 38\n"
        self.assertEqual(lookup(other + disk * 2, 7), 38)
        for bad in (other, disk + disk.replace(b"38", b"37"), disk.replace(b"38", b"29"),
                    disk.replace(b".0 ", b".1 "), disk.replace(b"pin 1", b"pin 0")):
            self.assertIsNone(lookup(bad, 7))

    def test_park_needs_two_complete_restarts_without_sleep(self):
        verify = runner["park_verified"]
        cycle = b"suspend: park-test: 5 of 5 CPUs restarted\n"
        count = b"PBP_RESUMES\n0\n"
        self.assertTrue(verify(cycle * 2 + count, 6))
        for invalid in (cycle + count, cycle * 2, cycle * 2 + b"PBP_RESUMES\n1\n",
                        cycle * 2 + count + b"stuck at stage 2",
                        cycle * 2 + count + b"SYSTEM_SUSPEND entry=0xffff",
                        cycle + cycle.replace(b"5 of", b"4 of") + count):
            self.assertFalse(verify(invalid, 6))
        self.assertFalse(verify(cycle * 2 + count, 4))
        timeout = b"suspend: park IPI timeout, cancelled before CPU_OFF\n"
        marker = b"PBP_CANCELLED\n"
        self.assertTrue(verify(timeout + marker + cycle * 2 + count, 6, True))
        self.assertFalse(verify(timeout + marker + cycle * 2 + count, 6))
        for invalid in (timeout, b"\n" + marker, b"\n" + marker + timeout, timeout * 2 + marker):
            self.assertFalse(verify(invalid + cycle * 2 + count, 6, True))
        late = b"suspend: CPU_OFF timeout, 5 of 5 attempted, 0 refused, 5 restarted\n"
        log = late + marker + cycle * 2 + count
        self.assertTrue(verify(log, 6, delayed_off=True))
        self.assertFalse(verify(log.replace(b"5 restarted", b"4 restarted"), 6, delayed_off=True))
        self.assertFalse(verify(log, 6, missed_ipi=True))
        self.assertFalse(verify(log, 6))

    def test_shell_success_does_not_erase_daemon_failure(self):
        panic = b"thread 'main' (1) panicked at src/bin/profiled.rs:131:39:"
        self.assertEqual(boot_failures(panic + b"\r\nPBP_SHELL_OK\r\n"), [panic.decode()])
        self.assertEqual(boot_failures(b"Found no CPUs with profiling enabled, exiting\r\n"), [])

    def test_freeze_requires_interrupt_between_two_timer_wakes(self):
        probe = runner["FreezeProbe"](None, "3", 6)
        timer = b"suspend: freeze ended by timer after 1000 ms, 1 waits, 5 of 5 CPUs restarted\n"
        spi = timer.replace(b"timer", b"interrupt").replace(b"1000", b"420").replace(b"1 waits", b"21 waits")
        log = timer + spi + timer + b"PBP_RESUMES\n0\n"
        self.assertFalse(probe.verified(log))
        probe.index = 2
        self.assertTrue(probe.verified(log))
        for old, new in [(b"420", b"5000"), (b"1000", b"500"), (b"5 of 5", b"4 of 5"),
                         (b"1 waits", b"0 waits"), (b"1 waits", b"50 waits"),
                         (b"21 waits", b"4000 waits"),
                         (b"interrupt", b"timer"), (b"RESUMES\n0", b"RESUMES\n1")]:
            with self.subTest(old=old):
                self.assertFalse(probe.verified(log.replace(old, new)))
        self.assertFalse(probe.verified(spi + timer + timer + b"PBP_RESUMES\n0\n"))
        self.assertFalse(probe.verified(log + b"SYSTEM_SUSPEND entry=0x1234"))

    def test_direct_wake_requires_both_driver_deliveries_and_no_periodic_poll(self):
        probe = runner["OwnedWakeProbe"](None, "3", 6)
        timer = b"suspend: freeze ended by timer after 1000 ms, 1 waits, 5 of 5 CPUs restarted\n"
        spi = timer.replace(b"timer", b"interrupt").replace(b"1000", b"600")
        log = timer + spi + b"PBP_WAKE_HELD\nPBP_WAKE_DELIVERED\n" + timer + b"PBP_RESUMES\n0\n"
        probe.index = 2
        self.assertTrue(probe.verified(log))
        for old, new in [(b"600 ms, 1 waits", b"600 ms, 30 waits"),
                         (b"PBP_WAKE_HELD\n", b""), (b"PBP_WAKE_DELIVERED", b""),
                         (b"PBP_WAKE_HELD", b"PBP_WAKE_DELIVERED\nPBP_WAKE_HELD")]:
            self.assertFalse(probe.verified(log.replace(old, new)))

    def test_input_probe_requires_both_stages_before_shell_success(self):
        verified = runner["input_verified"]
        log = b"PBP_INPUT_CLOSE\nPBP_INPUT_OK\nPBP_SHELL_OK\n"
        self.assertTrue(verified(log))
        for marker in log.splitlines():
            self.assertFalse(verified(log.replace(marker, b"other")))
            self.assertFalse(verified(log + marker + b"\n"))
        self.assertFalse(verified(b"PBP_INPUT_OK\nPBP_INPUT_CLOSE\nPBP_SHELL_OK\n"))

    def test_system_suspend_requires_complete_ordered_firmware_and_disk_evidence(self):
        times = runner["suspend_times"]
        log = (b"NOTICE:  BL31: v2.16.0\nPSCI 1.1 using smc conduit from device tree\n"
               b"PBP_GENERATION=0\n")
        for n, ms in [(1, 0), (2, 3)]:
            log += (b"suspend: SYSTEM_SUSPEND entry=0x1a0 ctx=0x22\n"
                    b"suspend: resume entry reached (0)\n"
                    b"suspend: back from SYSTEM_SUSPEND: Ok(())\n"
                    b"suspend: resumed after %d ms of counter time; 5 of 5 CPUs restarted\n"
                    b"PBP_GENERATION=%d\n512 bytes copied\nPBP_AWAKE\n" % (ms, n))
        log += b"PBP_ACCESS\n"
        self.assertEqual(times(log, 6), [0, 3])
        marker = b"PBP_GENERATION="
        record = b"2026-12-29T15-39-42.847Z [@ohcid:497 INFO] restored\n"
        self.assertEqual(times(log.replace(marker, record * 3 + b"SCSI initialized\n" + marker), 6), [0, 3])
        for noise in (b"10\n", b"1\n", b"error\n", record + b"0\nwrong\n"):
            self.assertIsNone(times(log.replace(marker + b"2", marker + noise + b"2"), 6))
        self.assertIsNone(times(log, 4))
        for before, after in [(b"BL31", b"BL33"), (b"smc", b"hvc"),
                              (b"entry=0x1a0", b"entry=0x0"), (b"Ok(())", b"Err(-1)"),
                              (b"PBP_GENERATION=2", b"PBP_GENERATION=1"),
                              (b"resume entry reached (0)", b"resume entry reached (-1)"),
                              (b"5 of 5", b"4 of 5"), (b"512 bytes copied", b""),
                              (b"PBP_AWAKE", b"PBP_AWAKE\nPBP_AWAKE"),
                              (b"PBP_ACCESS", b"PBP_OTHER")]:
            with self.subTest(event=before):
                self.assertIsNone(times(log.replace(before, after, 1), 6))

    def test_resume_requires_new_nvme_queues_before_each_read(self):
        verified = runner["nvme_resume_verified"]
        log = b""
        for n in (1, 2):
            log += (b"suspend: back from SYSTEM_SUSPEND: Ok(())\n"
                    b"nvmed: I/O queue entries SQ=64 CQ=128\n"
                    b"nvmed: restored controller and namespaces for resume %d\n"
                    b"512 bytes copied\nPBP_AWAKE\n" % n)
        self.assertTrue(verified(log))
        for token in (b"Ok(())", b"I/O queue entries", b"resume 1", b"resume 2",
                      b"512 bytes copied", b"PBP_AWAKE"):
            self.assertFalse(verified(log.replace(token, b"", 1)))
        self.assertFalse(verified(log.replace(b"resume 1", b"resume 10")))
        self.assertFalse(verified(log + b"nvmed: offline after resume 2"))

    def test_mounted_nvme_requires_correct_sizes_and_both_conflicts(self):
        verify = runner["nvme_access_verified"]
        path = b"/scheme/disk.test/1"
        log = (b"\nPBP_ACCESS\n536870912\n400556032\n"
               b"dd: failed to open '/scheme/disk.test/1': No record locks available\nBUSY_DISK\n"
               b"dd: failed to open '/scheme/disk.test/1p2': No record locks available\nBUSY_ROOT\n"
               b"1+0 records in\n1+0 records out\n512 bytes copied, 0.02 s, 25 kB/s\n"
               b"PBP_ACCESS_END\n1+0 records in\n1+0 records out\n1 byte copied, 0.01 s, 100 B/s\n"
               b"PBP_EOF_END\n")
        sizes = (536870912, 400556032)
        self.assertTrue(verify(log, path, sizes))
        self.assertFalse(verify(log, path, sizes[::-1]))
        for token in (b"536870912", b"400556032", b"BUSY_DISK", b"BUSY_ROOT", b"1p2",
                      b"No record locks available", b"512 bytes copied", b"PBP_ACCESS_END",
                      b"1 byte copied", b"PBP_EOF_END"):
            with self.subTest(token=token):
                self.assertFalse(verify(log.replace(token, b""), path, sizes))
        failure = b"dd: IO error: Value too large for defined data type\nEOF_FAILED\n"
        self.assertFalse(verify(log.replace(b"PBP_EOF_END", failure + b"PBP_EOF_END"), path, sizes))

    def test_offline_nvme_needs_one_error_and_no_published_scheme(self):
        verify = runner["nvme_error_verified"]
        log = (b"Serial: PBPFAIL\nnvmed: first read OK on good/1\n"
               b"command NvmeCmd {\n} failed with status 0x281\n"
               b"nvmed: bad/1 first read failed: Err(EIO)\n"
               b"nvmed: bad offline: no readable namespaces\n"
               b"PBP_DISKS\ngood\nPBP_DISKS_END\n")
        self.assertTrue(verify(log, "good", "bad", "error"))
        self.assertTrue(verify(log.split(b"PBP_DISKS")[0] + log, "good", "bad", "error"))
        retry = b"later: nvmed: bad/1 first read failed: Err(EIO)\n"
        self.assertFalse(verify(retry + log, "good", "bad", "error"))
        self.assertFalse(verify(b"later: command NvmeCmd {\n" + log, "good", "bad", "error"))
        for needle in [b"PBPFAIL", b"first read OK", b"Err(", b"offline", b"\ngood\n", b"DISKS_END"]:
            self.assertFalse(verify(log.replace(needle, b"wrong"), "good", "bad", "error"))
        both = log.replace(b"\ngood\n", b"\ngood\nbad\n")
        self.assertFalse(verify(both, "good", "bad", "error"))
        mixed = both.replace(b"bad offline: no readable namespaces", b"first read OK on bad/2")
        self.assertFalse(verify(mixed, "good", "bad", "mixed"))
        self.assertTrue(verify(mixed + b"PBP_NS_MISSING\n4096 bytes copied\nPBP_NS_OK\n", "good", "bad", "mixed"))
        self.assertFalse(verify(log, "good", "bad", "timeout"))
        timeout = log.replace(b"no readable namespaces", b"first read timed out")
        self.assertTrue(verify(timeout, "good", "bad", "timeout"))

    def test_metadata_never_reaches_the_first_read(self):
        verify = runner["nvme_error_verified"]
        log = (b"Serial: PBPFAIL\nnvmed: first read OK on good/1\n"
               b"nvmed: namespace 1: unsupported metadata\n"
               b"NSID: 2 Size: 2048 Capacity: 2048\n"
               b"nvmed: first read OK on bad/2\n"
               b"PBP_DISKS\ngood\nbad\nPBP_DISKS_END\nPBP_NS_MISSING\n4096 bytes copied\nPBP_NS_OK\n")
        self.assertTrue(verify(log, "good", "bad", "metadata"))
        for needle in [b"unsupported metadata", b"2048", b"bad/2", b"NS_MISSING", b"4096 bytes", b"NS_OK"]:
            self.assertFalse(verify(log.replace(needle, b"wrong"), "good", "bad", "metadata"))
        self.assertFalse(verify(b"command NvmeCmd {\n" + log, "good", "bad", "metadata"))

    def test_abort_without_panic_and_failed_units(self):
        abort = b"[ProcMgr] CRASH DUMP: pid=47 (/usr/bin/audiod) sig=6 fault=0x0"
        unit = b'init: env -i "ion" failed with exit status: 1'
        irq = b"unexpected irq num 1023"
        serial = b"\r\n".join((abort, irq, unit, irq, b"PBP_SHELL_OK"))
        self.assertEqual(boot_failures(serial), [abort.decode(), irq.decode(), unit.decode()])
        trap = abort.replace(b"audiod", b"port-yield-probe")
        self.assertTrue(boot_failures(trap))
        self.assertEqual(boot_failures(trap + b"\n" + abort, yield_probe=True), [abort.decode()])
        self.assertTrue(boot_failures(b"daemon: ihdad exited without notifying readiness"))

    def test_partition_offsets(self):
        table = dict(label="gpt", unit="sectors", sectorsize=512, partitions=[
            dict(start=2048, size=2048, name="EFI"),
            dict(start=4096, size=8192, name="REDOX")])
        offsets = image_check["partitions"]
        length = 12288 * 512
        self.assertEqual(offsets(table, length), {"EFI": 1 << 20, "REDOX": 2 << 20})
        with self.assertRaises(ValueError):
            offsets(table, length - 1)
        table["partitions"][0]["size"] += 1
        with self.assertRaises(ValueError):
            offsets(table, length)
        table["partitions"].pop()
        with self.assertRaises(ValueError):
            offsets(table, length)

    def test_image_mismatch_and_existing_probe_path(self):
        with tempfile.TemporaryDirectory() as d:
            original = Path(d) / "source"
            other = Path(d) / "existing"
            original.write_bytes(b"same length")
            other.write_bytes(b"wrong bytes")
            with self.assertRaisesRegex(ValueError, "differs from staged"):
                image_check["compare"](original, other, "driver")
            for path in original, other:
                with self.assertRaisesRegex(ValueError, "unused"):
                    image_check["prepare_runtime"](Path(d), original, 0, None, path)
            self.assertEqual(original.read_bytes(), b"same length")
            self.assertEqual(other.read_bytes(), b"wrong bytes")

    def test_profile_variants_are_not_merged_by_name(self):
        captures = {p: {"packages": {"tool": ["revision", digest]}} for p, digest in
                    (("minimal", "a"), ("desktop", "a"), ("full", "b"))}
        self.assertEqual(recorder["package_table"](captures).splitlines()[1:], [
            "tool\tminimal,desktop\trevision\ta", "tool\tfull\trevision\tb"])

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
        expected = {"base", "bootloader", "kernel", "relibc", "libstdcxx"}
        self.assertEqual(selected_packages(log, "minimal"), expected)
        noisy = "  - memsys3\n  + json\nLibrary feature flags: ...\n" + log + "  + unrelated\n"
        self.assertEqual(selected_packages(noisy, "minimal"), expected)
        self.assertEqual(selected_packages(log.replace("  + base", "  + old") + noisy, "minimal"),
                         expected)
        with self.assertRaises(ValueError):
            selected_packages(log + "redox_installer --config-name=minimal --repo-binary\n", "minimal")
        with self.assertRaises(ValueError):
            selected_packages(log, "full")
        with self.assertRaises(ValueError):
            selected_packages(log.split("mv ")[0], "minimal")
        with self.assertRaises(ValueError):
            selected_packages(log.replace("  + base", ""), "minimal")
