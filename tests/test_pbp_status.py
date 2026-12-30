import hashlib
import io
from pathlib import Path
import runpy
import unittest

STATUS = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts/pbp-status.py"))


def report(data):
    return b"tag" + len(data).to_bytes(4, "big") + data


class BoardStatus(unittest.TestCase):
    def test_status_and_short_reads(self):
        frame = report(b"Redox redox 0.5.12\n")
        receive = STATUS["receive"]
        self.assertEqual(receive(io.BytesIO(frame), "tag"), "Redox redox 0.5.12\n")
        for partial in (frame[:2], frame[:6], frame[:-1], report(b""), report(b"other")):
            with self.assertRaises(ValueError):
                receive(io.BytesIO(partial), "tag")
        with self.assertRaises(ValueError):
            receive(io.BytesIO(frame), "old")

    def test_lid_pin_and_backlight(self):
        report = ("0xff320010: 00008000\n0xff320050: 00004a68\n0xff730004: 00402009\n"
                  "0xff730050: 007dbc83\nstate=open\nbrightness=100\n0xff730050: 0075bc83\n")
        parse = STATUS["lid_snapshot"]
        self.assertEqual(parse(report), dict(mux=0, bias="pull-down", direction="input",
                                            level_before=1, level_after=1, lid="open", brightness=100))
        close = report.replace("bc83", "bc81").replace("open", "closed").replace("100", "0")
        close = close.replace("4a68", "4a64")
        self.assertEqual(parse(close), dict(mux=0, bias="pull-up", direction="input",
                                           level_before=0, level_after=0, lid="closed", brightness=0))
        self.assertEqual(parse(report.replace("0075bc83", "0075bc81"))["level_after"], 0)
        for bad in (report + report, report.split("brightness")[0], report.replace("ff730004", "ff730000")):
            with self.assertRaises(ValueError):
                parse(bad)
        self.assertNotIn("-w", STATUS["LID_CHECKS"])

    def test_package_inventory(self):
        verify = STATUS["verify_packages"]
        report = "Redox kernel\n1: kernel\n2: base\n"
        verify(report, ["base", "kernel"])
        for bad in ("", report.replace("2:", "3:"), report.replace("base", "kernel"),
                    report + "3: extra\n", report.replace("base", "other")):
            with self.assertRaises(ValueError):
                verify(bad, ["base", "kernel"])

    def test_profile_requires_clean_exit(self):
        log = b"Found no CPUs with profiling enabled, exiting\n"
        receive = STATUS["receive"]
        self.assertTrue(receive(io.BytesIO(report(b"0:" + log)), "tag", "profiled"))
        with self.assertRaises(ValueError):
            receive(io.BytesIO(report(b"101:" + log)), "tag", "profiled")

    def test_runtime_requires_success_and_the_expected_marker(self):
        receive = STATUS["receive"]
        receive(io.BytesIO(report(b"0:PBP_UNWIND_OK\n")), "tag", "unwind")
        receive(io.BytesIO(report(b"0:PBP_CXX_OK\n")), "tag", "cxx")
        with self.assertRaises(ValueError):
            receive(io.BytesIO(report(b"0:PBP_UNWIND_OK\n")), "tag", "cxx")
        for bad in (b"1:PBP_UNWIND_OK", b"0:", b"0:Name: static"):
            with self.assertRaises(ValueError):
                receive(io.BytesIO(report(bad)), "tag", "unwind")

    def test_board_commands_are_single_lines(self):
        args = ("10.42.0.139", "10.42.0.1", 24000, "tag")
        cases = [STATUS["command"](*args)]
        self.assertIn(b"/scheme/sys/log", cases[0])
        self.assertNotIn(b"dmesg", cases[0])
        for name in STATUS["EXPECTED"].keys() - {"status", "native"}:
            staged = (f"--check-{name} PBP_{name.upper()}_OK".encode()
                      if name in ("wake", "timeout") else b"staged")
            test = STATUS["test_command"](*args, staged, name)
            self.assertIn(hashlib.sha256(staged).hexdigest().encode(), test)
            if name in ("wake", "timeout"):
                self.assertIn(f"run([p,'--check-{name}']".encode(), test)
            elif name == "slots":
                self.assertIn(b"run([p,'status']", test)
            cases.append(test)
        with self.assertRaises(ValueError):
            STATUS["test_command"](*args, b"staged", "unknown")
        for cmd in cases:
            self.assertLess(len(cmd), 4096)
            self.assertTrue(cmd.endswith(b"\r"))
            self.assertEqual(len(cmd.splitlines()), 1)
            program = cmd.split(b'python3 -c "', 1)[1].removesuffix(b'"\r')
            compile(program, "<board>", "exec")

    def test_native_report_sends_no_program(self):
        args = ("10.42.0.139", "10.42.0.1", 24000, "a" * 24)
        self.assertEqual(STATUS["native_command"](*args),
                         b"/usr/bin/pbp-report 10.42.0.139:24000 10.42.0.1 " + b"a" * 24 + b"\r")
        with self.assertRaises(ValueError):
            STATUS["test_command"](*args, b"staged", "native")
        data = b"Redox redox\n[power/thermal]\n"
        self.assertEqual(STATUS["receive"](io.BytesIO(report(data)), "tag", "native"), data.decode())

    def test_light_verification_requires_a_new_complete_cycle(self):
        def sample(cycles, tick):
            cpus = "".join(f"cpu{i} 1 2 3 {tick} 0 4\n" for i in range(6))
            return ("Redox redox\n[sys/resume_count]\n0\n[power/backlight]\nbrightness=57\n"
                    f"[sys/stat]\n{cpus}[sys/log]\nfreezes={cycles} parks=2\n"
                    "last_freeze=timer elapsed_ms=3000 waits=299 restarted=5 total=5\n")

        before = STATUS["light_snapshot"](sample(2, 100))
        after = sample(3, 102)
        verify = STATUS["verify_light"]
        verify(before, after)
        for old, new in (("freezes=3", "freezes=2"), ("parks=2", "parks=3"),
                         ("count]\n0", "count]\n1"), ("57", "100"), ("cpu5", "cpu4"),
                         ("cpu2 1 2 3 102", "cpu2 1 2 3 100"), ("timer", "interrupt"),
                         ("3000", "900"), ("299", "0"), ("restarted=5", "restarted=4")):
            with self.subTest(old=old), self.assertRaises(ValueError):
                verify(before, after.replace(old, new))
        with self.assertRaises(ValueError):
            STATUS["light_snapshot"]("Redox redox\n[sys/resume_count]\n0\n")

    def test_older_daemons_cannot_start_during_wake_check(self):
        for name in ("wake", "timeout"):
            for old in (b"old powerd", f"--check-{name}".encode(), f"PBP_{name.upper()}_OK".encode()):
                with self.assertRaises(ValueError):
                    STATUS["test_command"]("10.42.0.139", "10.42.0.1", 24000, "tag", old, name)
