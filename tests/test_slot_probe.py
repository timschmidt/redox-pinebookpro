"""Exercise serial evidence checks without emulating a machine."""
import copy
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from slot_probe import SlotProbe, nvme, roots
from slot_install import distinct_roots, source_partition
from slot_migration import check_layout

REPORT = dict(slots=dict(default="a", trial_attempts=2, disk_id="1" * 32),
              partitions=[dict(name="EFI", start=65536),
                          dict(name="REDOX_A", redoxfs_uuid="2" * 32),
                          dict(name="REDOX_B", redoxfs_uuid="3" * 32)])
PEER = copy.deepcopy(REPORT)
PEER["slots"]["disk_id"] = "4" * 32
PEER["partitions"][1]["redoxfs_uuid"] = "5" * 32
PEER["partitions"][2]["redoxfs_uuid"] = "6" * 32


def serial(action, running, detail, default, extra=""):
    return (f"System slot {running} ({action})\nRedoxFS {roots(REPORT)[running]}: 1 GiB\n"
            f"REDOX_SLOT_DISK={REPORT['slots']['disk_id']}\nPBP_SLOTS\n"
            f"disk: {nvme(2)}\nrunning: slot {running}{detail}\ndefault: slot {default}\n"
            + extra + "".join(f"slot {s} (partition {i}): " +
                              ("in use" if running == s else f"RedoxFS {roots(REPORT)[s]} (1 GiB)")
                              + "\n" for i, s in enumerate("AB", 2))
            + "PBP_SLOTS_END\n").encode()


class SlotProbeTests(unittest.TestCase):
    def test_manual_confirmation_needs_both_boot_records(self):
        probe = SlotProbe(REPORT, 2, manual=True)
        self.assertIn(b"redox-slot mark-good", probe.command())
        action = "trial boot, 1 more after this"
        before = serial(action, "B", " (trial boot, not confirmed yet)", "A",
                        "next boot: trial of slot B (1 boots left)\n")
        after = serial(action, "B", " (trial boot, confirmed)", "B")
        data = (before.replace(b"PBP_SLOTS_END", b"PBP_CHECKED").replace(b"PBP_SLOTS", b"PBP_PENDING")
                + b"redox-slot: slot B confirmed, it is the default now\n" + after)
        self.assertTrue(probe.verify(data)["manual_confirmation"])
        for bad in [after, data.replace(b"default: slot A", b"default: slot B"),
                    data.replace(b"not confirmed yet", b"confirmed"), data.replace(b"1 boots", b"0 boots"),
                    data.replace(b"slot B confirmed", b"slot A confirmed")]:
            with self.assertRaises(ValueError):
                probe.verify(bad)
        with self.assertRaises(ValueError):
            SlotProbe(REPORT, 2, switch=True, manual=True)

    def test_map_sfdisk_to_zero_based_redox_partitions(self):
        for path, node, index in [("disk.img", "disk.img3", 2), ("/tmp/p1", "/tmp/p1p4", 3),
                                  ("a b", "a b1", 0)]:
            self.assertEqual(source_partition(Path(path), dict(node=node)), index)
        for name in ("3", "disk3", "disk.img0", "disk.img03", "disk.img129",
                     "disk.img-2", "disk.imgp3", "disk.img"):
            with self.subTest(name=name), self.assertRaises(ValueError):
                source_partition(Path("disk.img"), dict(node=name))

    def test_update_requires_a_third_filesystem_identity(self):
        self.assertEqual(len(distinct_roots(REPORT, PEER["partitions"][1])), 3)
        for value in roots(REPORT).values():
            with self.assertRaises(ValueError):
                distinct_roots(REPORT, dict(redoxfs_uuid=value))

    def test_migration_preserves_esp_root_and_contiguous_slot_boundaries(self):
        esp = dict(name="EFI", start=65536, size=262144, type="esp", uuid="1", attrs="boot")
        root = dict(name="REDOX", start=327680, size=3864576, type="system", uuid="2")
        origin = dict(id="disk", partitions=[esp, root])
        migrated = dict(id="disk", lastlba=4194270, partitions=[
            esp.copy(), dict(root, name="REDOX_A", size=1931264),
            dict(root, name="REDOX_B", start=2258944, size=1933312, uuid="3")])
        check_layout(origin, migrated)
        for i, field, value in [(0, "attrs", ""), (0, "uuid", "5"), (1, "start", 327681),
                                (1, "uuid", "4"), (2, "uuid", "2"), (2, "size", 1),
                                (2, "name", "DATA"), (2, "start", 2258943), (2, "type", "ms")]:
            bad = copy.deepcopy(migrated)
            bad["partitions"][i][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                check_layout(origin, bad)

    def test_confirmation_on_the_second_disk_and_refusal_on_the_first(self):
        probe = SlotProbe(REPORT, 2, peer=PEER, peer_slot=1)
        boot = serial("trial boot, 1 more after this", "B", " (trial boot, confirmed)", "B")
        peer = (f"redox-slot: {nvme(1)}: not the boot disk\nPBP_REFUSED\n"
                f"disk: {nvme(1)}\nrunning: not booted from a slot on this disk\n"
                "default: slot A\nnext boot: trial of slot B (2 boots left)\n"
                f"slot A (partition 2): RedoxFS {roots(PEER)['A']} (1 GiB)\n"
                f"slot B (partition 3): RedoxFS {roots(PEER)['B']} (1 GiB)\n"
                "PBP_PEER_END\n").encode()
        self.assertEqual(probe.verify(boot + peer)["peer_refused"], nvme(1))
        for needle in [b"confirmed", b"00-02", b"2 boots", b"not the boot disk", b"REFUSED",
                       b"33333333-", b"22222222-", b"55555555-", b"66666666-", b"REDOX_SLOT_DISK"]:
            with self.subTest(needle=needle), self.assertRaises(ValueError):
                probe.verify((boot + peer).replace(needle, b"wrong"))
        with self.assertRaises(ValueError):
            probe.verify(boot + boot + peer)

    def test_disallow_cloned_roots_and_duplicate_disks(self):
        with self.assertRaises(ValueError):
            SlotProbe(REPORT, 2, peer=REPORT, peer_slot=1)
        peer = copy.deepcopy(PEER)
        peer["partitions"][1]["redoxfs_uuid"] = REPORT["partitions"][2]["redoxfs_uuid"]
        with self.assertRaises(ValueError):
            SlotProbe(REPORT, 2, peer=peer, peer_slot=1)
        peer["partitions"][1] = REPORT["partitions"][2]
        with self.assertRaises(ValueError):
            SlotProbe(REPORT, 2, peer=peer, peer_slot=1)

    def test_switch_does_not_consume_a_trial(self):
        probe = SlotProbe(REPORT, 2, switch=True)
        text = serial("chosen in the boot menu", "A", "", "A",
                      "next boot: trial of slot B (2 boots left)\n")
        self.assertTrue(probe.verify(text)["menu_switch"])
        with self.assertRaises(ValueError):
            probe.verify(text.replace(b"2 boots", b"1 boots"))

    def test_rollback_requires_an_exhausted_trial(self):
        probe = SlotProbe(REPORT, 2, rollback=True)
        text = serial("trial of the other slot ran out of tries", "A", "", "A",
                      "last trial that did not confirm: slot B\n")
        self.assertEqual(probe.verify(text)["interrupted_attempts"], 2)
        with self.assertRaises(ValueError):
            probe.verify(text.replace(b"last trial", b"stale"))
        for n in (0, 4):
            report = copy.deepcopy(REPORT)
            report["slots"]["trial_attempts"] = n
            with self.assertRaises(ValueError):
                SlotProbe(report, 2, rollback=True)

    def test_readonly_keeps_the_original_attempt_count(self):
        probe = SlotProbe(REPORT, 2, readonly=True)
        warning = b"Warning: could not update redox\\slot, using default\n"
        text = serial("", "A", "", "A", "next boot: trial of slot B (2 boots left)\n")
        text = text.replace(b"slot A ()", b"slot A")
        self.assertTrue(probe.verify(warning + text)["readonly_fallback"])
        with self.assertRaises(ValueError):
            probe.verify(text)
        with self.assertRaises(ValueError):
            probe.verify(warning + text.replace(b"2 boots", b"1 boots"))
