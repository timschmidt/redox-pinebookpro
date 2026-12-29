"""Exercise the image builder's checkpoints without a network or FUSE mount."""
import argparse
import importlib.util
import io
import json
import os
from contextlib import redirect_stdout
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location("reproduce_images", SCRIPTS / "reproduce-images.py")
builder = importlib.util.module_from_spec(spec)
spec.loader.exec_module(builder)


class ImageBuild(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = root = Path(tmp.name)
        self.work = root / "work"
        self.work.mkdir()
        (root / "firmware").write_text("EFI")
        self.args = argparse.Namespace(work=self.work, firmware=root / "firmware", cache=root / "cache",
                                       profile=None, all=True, resume=False, seconds=1,
                                       offline_inputs=True)

    def test_workspace_lock_and_setup_marker(self):
        with builder.workspace(self.work, False):
            with self.assertRaisesRegex(ValueError, "Another builder"):
                with builder.workspace(self.work, False):
                    self.fail()
        keep = self.work / "keep"
        keep.write_text("preserve")
        for resume in (False, True):
            with self.assertRaises(ValueError):
                with builder.workspace(self.work, resume):
                    self.fail()
        self.assertEqual(keep.read_text(), "preserve")

    def test_snapshot_uses_symlink_destinations_modes_and_contents(self):
        for name in ("setup-pinebookpro.py", "host-bin/wget", "build-host-tools.sh",
                     "build-autoconf-2.69.sh", "host-archive.sh", "image_inputs.py"):
            path = self.root / "scripts" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
        sources = self.root / "sources"
        sources.mkdir()
        path = sources / "boot"
        path.write_text("one")
        snapshots = [builder.snapshot(self.root)]
        path.write_text("two")
        snapshots.append(builder.snapshot(self.root))
        path.chmod(0o755)
        snapshots.append(builder.snapshot(self.root))
        link = sources / "link"
        link.symlink_to("boot")
        snapshots.append(builder.snapshot(self.root))
        link.unlink()
        link.symlink_to("missing")
        snapshots.append(builder.snapshot(self.root))
        self.assertEqual(len(set(snapshots)), len(snapshots))

    def test_private_environment_and_retry_logs(self):
        with patch.dict(os.environ, COOKBOOK_OFFLINE="true", RUSTFLAGS="host", GOROOT_BOOTSTRAP="/host/go",
                        CARGO_TARGET_DIR="old-target", COOKBOOK_CLEAN_TARGET="false"):
            env = builder.environment(self.work, self.args.cache)
        for key in ("COOKBOOK_OFFLINE", "RUSTFLAGS", "CARGO_TARGET_DIR", "GOROOT_BOOTSTRAP"):
            self.assertNotIn(key, env)
        self.assertEqual(env["COOKBOOK_BINARY_REPO"], str(self.args.cache / "pkg"))
        self.assertEqual(env["COOKBOOK_CONFIG_SUB"], str(builder.ROOT / "inputs/gnu-config/config.sub"))
        self.assertEqual(env["COOKBOOK_CLEAN_TARGET"], "true")
        self.assertEqual(env["CARGO_HOME"], str(self.work / ".build/cargo-home"))
        log = self.work / "image.log"
        with redirect_stdout(io.StringIO()):
            for marker in ("old", "new"):
                builder.run(log, [sys.executable, "-c", f"print('{marker}')"], self.work, env)
        self.assertEqual(log.read_text(), "new\n")
        self.assertEqual(next(self.work.glob("image.log.previous-*")).read_text(), "old\n")

    def test_resume_only_reuses_verified_stages(self):
        calls = []
        stop = True
        self.args.all = False

        def run(log, cmd, cwd, env):
            nonlocal stop
            calls.append(log.stem)
            log.write_text(log.stem)
            if log.stem in builder.PROFILES:
                disk = builder.artifacts(self.work, log.stem, False)[0]
                disk.parent.mkdir(parents=True)
                disk.write_text(log.stem)
            if log.stem.startswith("boot-"):
                self.assertIn("--package-test", cmd)
                if stop:
                    stop = False
                    raise ValueError("timeout")
                evidence = log.parent / log.stem.removeprefix("boot-")
                evidence.mkdir()
                (evidence / "result.json").write_text("{}")
            if log.stem.startswith("capture-"):
                profile = log.stem.removeprefix("capture-")
                result = {"image": {"guest_inventory_verified": True}}
                builder.save(log.parent / profile / "inputs.json", result)
            if log.stem == "inputs":
                self.assertIn("--offline", cmd)
                self.assertEqual(cmd.count("--profile"), 3 if self.args.all else 1)

        with (patch.object(builder, "origins", return_value={"redox": "origin"}) as origins,
              patch.object(builder, "run", side_effect=run),
              patch.object(builder, "snapshot", return_value="snapshot"),
              redirect_stdout(io.StringIO())):
            with self.assertRaisesRegex(ValueError, "timeout"):
                builder.build(self.args, "qemu")
            state = json.loads((self.work / builder.STATE).read_text())
            self.assertEqual(state["pending"], "minimal")
            self.assertEqual(state["complete"], [])
            self.args.resume = True
            self.args.all = True
            with self.assertRaisesRegex(ValueError, "Finish the current selection"):
                builder.build(self.args, "qemu")
            self.args.all = False
            origins.return_value = {"redox": "modified"}
            with self.assertRaisesRegex(ValueError, "Changed build inputs"):
                builder.build(self.args, "qemu")
            origins.return_value = {"redox": "origin"}
            disk = builder.artifacts(self.work, "minimal", False)[0]
            disk.write_text("different")
            with self.assertRaisesRegex(ValueError, "mismatched"):
                builder.build(self.args, "qemu")
            disk.write_text("minimal")
            builder.build(self.args, "qemu")
            self.args.profile = ["desktop"]
            with self.assertRaisesRegex(ValueError, "only append"):
                builder.build(self.args, "qemu")
            self.args.profile = None
            self.args.all = True
            checkpoint = self.work / builder.STATE
            before = checkpoint.read_bytes()
            disk.write_text("tampered")
            with self.assertRaisesRegex(ValueError, "mismatched"):
                builder.build(self.args, "qemu")
            self.assertEqual(checkpoint.read_bytes(), before)
            disk.write_text("minimal")
            builder.build(self.args, "qemu")
            self.assertEqual(json.loads(checkpoint.read_text())["profiles"], list(builder.PROFILES))
            self.assertEqual(calls.count("setup"), 1)
            self.assertEqual(calls.count("host-tools"), 1)
            phases = [name for name in calls if name in builder.PROFILES or
                      name.startswith(("boot-", "capture-"))]
            self.assertEqual(phases, ["minimal", "boot-minimal", "boot-minimal", "capture-minimal",
                                      "desktop", "boot-desktop", "capture-desktop",
                                      "full", "boot-full", "capture-full"])
            self.assertEqual(calls[-1], "inventory")
            calls.clear()
            builder.build(self.args, "qemu")
            self.assertEqual(calls, ["inventory"])
            (self.work / "evidence/minimal/inputs.json").write_text("{}")
            with self.assertRaisesRegex(ValueError, "mismatched"):
                builder.build(self.args, "qemu")


if __name__ == "__main__":
    unittest.main()
