"""Check the Redox compiler and signed binary package input cache."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import image_inputs as inputs


def write(path, body):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body)
    return path


class ImageInputs(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.root = root
        self.redox = root / "build/redox"
        self.cache = root / "cache"
        self.lock = root / "lock"
        self.fresh = root / "fresh"
        write(self.fresh / "mk/prefix.mk", "")
        override = patch.object(inputs, "ROOT", root)
        override.start()
        self.addCleanup(override.stop)
        outputs = redirect_stdout(io.StringIO())
        outputs.__enter__()
        self.addCleanup(outputs.__exit__, None, None, None)
        self.download = patch.object(subprocess, "run", side_effect=AssertionError("network"))
        self.download.start()
        self.addCleanup(self.download.stop)
        self.local = root / "repo"
        index, key = inputs.repository(self.redox, self.local)
        write(index, '[packages]\n"lib.dev" = "' + "a" * 64 + '"\n')
        write(key, "public")
        for tool in inputs.TOOLS:
            write(self.redox / "prefix" / inputs.TARGET / tool, tool)
        write(root / "sources/redox/recipes/core/lib/recipe.toml", "")
        target = self.redox / "recipes/core/lib/target" / inputs.TARGET
        self.archive = write(target / "source.dev.pkgar", "package")
        self.meta = write(target / "source.dev.toml", f"""name = "lib.dev"
target = "{inputs.TARGET}"
network_size = 7
blake3 = "{'a' * 64}"
""")
        write(self.redox / "build/id_ed25519.toml", "builder key")
        write(target / "stage.pkgar", "builder package")
        write(target / "source_other.pkgar", "not a source")
        write(self.redox / "recipes/core/lib/source/target" / inputs.TARGET / "source.pkgar",
              "untracked build")
        self.pkg = self.cache / inputs.PKG / "lib.dev.pkgar"

    def capture(self):
        inputs.capture(self.redox, self.lock, self.cache, self.local)

    def test_capture_restores_only_cookbook_inputs(self):
        self.capture()
        lock = inputs.read_lock(self.lock)
        self.assertEqual(set(lock), inputs.REQUIRED | {f"{inputs.PKG}/lib.dev.{ext}"
                                                        for ext in ("toml", "pkgar")})
        self.assertEqual(set(lock), {p.relative_to(self.cache).as_posix()
                                    for p in self.cache.rglob("*") if p.is_file()})
        self.assertEqual(self.pkg.read_bytes(), self.archive.read_bytes())
        with self.assertRaisesRegex(ValueError, "new lock"):
            self.capture()
        inputs.prepare(self.lock, self.cache)
        for _ in range(2):
            inputs.prepare(self.lock, self.cache, self.fresh, offline=True)
            for tool in inputs.TOOLS:
                dest = self.fresh / "prefix" / inputs.TARGET / tool
                self.assertEqual(dest.read_text(), tool)

    def test_verify_does_not_create_missing_files(self):
        self.capture()
        key = self.cache / inputs.KEY
        key.unlink()
        with self.assertRaisesRegex(ValueError, "Missing"):
            inputs.prepare(self.lock, self.cache)
        self.assertFalse(key.exists())
        inputs.prepare(self.lock, self.cache, self.fresh, offline=True)
        self.assertEqual(key.read_text(), "public")
        self.pkg.unlink()
        with self.assertRaisesRegex(ValueError, "Missing"):
            inputs.prepare(self.lock, self.cache, self.fresh, offline=True)
        self.assertFalse(self.pkg.exists())

    def test_bad_archive_never_overwritten(self):
        self.capture()
        self.pkg.write_text("altered")
        with self.assertRaisesRegex(ValueError, "mismatched"):
            inputs.prepare(self.lock, self.cache, self.fresh)
        self.assertEqual(self.pkg.read_text(), "altered")
        self.assertFalse((self.fresh / "prefix").exists())

    def test_bad_download_does_not_poison_cache(self):
        self.capture()
        self.pkg.unlink()

        def download(cmd, check):
            self.assertTrue(check)
            self.assertEqual(cmd[-1], f"https://{inputs.SERVER}/{inputs.PKG}/lib.dev.pkgar")
            Path(cmd[cmd.index("--output") + 1]).write_text("altered")

        with patch.object(subprocess, "run", side_effect=download):
            with self.assertRaisesRegex(ValueError, "mismatched"):
                inputs.prepare(self.lock, self.cache, self.fresh)
        self.assertFalse(self.pkg.exists())
        self.assertEqual([p for p in self.pkg.parent.iterdir() if p.is_dir()], [])

    def test_plan_checks_subsets_and_union_against_the_pinned_index(self):
        write(self.fresh / "target/release/repo", "")
        available = ["lib", "lib.dev", "app"]

        def cookbook(cmd, cwd, env, **kwargs):
            self.assertEqual(cwd, self.fresh)
            self.assertEqual(env["COOKBOOK_BINARY_REPO"], str(self.cache / "pkg"))
            self.assertEqual(env["COOKBOOK_OFFLINE"], "true")
            self.assertEqual(env["TARGET"], inputs.TARGET)
            self.assertIn("--display=binaries", cmd)
            profile = Path(cmd[2]).stem
            out = "lib.dev\nlib\n" if profile != "full" else "app\nlib\n"
            return subprocess.CompletedProcess(cmd, 0, stdout=out)

        def select(profiles, packages):
            return inputs.select_packages(self.fresh, self.cache, profiles, packages)

        with patch.object(subprocess, "run", side_effect=cookbook):
            self.assertEqual(select(["minimal"], available), ["lib", "lib.dev"])
            self.assertEqual(select(inputs.PROFILES, available), sorted(available))
            with self.assertRaisesRegex(ValueError, "unlocked inputs: lib.dev"):
                select(["desktop"], ["lib"])
            with self.assertRaisesRegex(ValueError, "Unused package inputs: stale"):
                select(inputs.PROFILES, available + ["stale"])

    def test_existing_compiler_is_checked(self):
        self.capture()
        dest = write(self.fresh / "prefix" / inputs.TARGET / inputs.TOOLS[0], "old")
        with self.assertRaisesRegex(ValueError, "mismatched"):
            inputs.prepare(self.lock, self.cache, self.fresh, offline=True)
        self.assertEqual(dest.read_text(), "old")

    def test_reject_extra_package_or_symlink(self):
        self.capture()
        extra = write(self.pkg.parent / "surprise.pkgar", "unused")
        with self.assertRaisesRegex(ValueError, "Unlisted"):
            inputs.prepare(self.lock, self.cache)
        extra.unlink()
        self.pkg.unlink()
        self.pkg.symlink_to(self.archive)
        with self.assertRaisesRegex(ValueError, "symlink"):
            inputs.prepare(self.lock, self.cache)
        subdir = self.cache / "pkg"
        subdir.rename(self.root / "external")
        subdir.symlink_to(self.root / "external", target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "symlink"):
            inputs.prepare(self.lock, self.cache)

    def test_lock_rejects_unpaired_packages_and_invalid_paths(self):
        self.capture()
        lock = inputs.read_lock(self.lock)
        for key in lock:
            with self.subTest(missing=key), self.assertRaises(ValueError):
                inputs.validate_files({k: v for k, v in lock.items() if k != key})
        for rel in ["../a", "/root/path", f"{inputs.PKG}/../name", f"{inputs.PKG}/.bad",
                    "other/toolchain.tar.gz", f"{inputs.PKG}/repo"]:
            with self.subTest(rel=rel), self.assertRaises(ValueError):
                inputs.validate_files(lock | {f"{rel}.{ext}": "a" * 64
                                              for ext in ("toml", "pkgar")})
        (self.lock / "sha256.json").write_text(json.dumps(lock | {inputs.KEY: "short"}))
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            inputs.prepare(self.lock, self.cache)

    def test_disagreeing_metadata_cannot_enter_lock(self):
        original = self.meta.read_text()
        for before, after in [("lib.dev", "wrong"), (inputs.TARGET, "other-target"),
                              ("size = 7", "size = 9"), ("a" * 64, "b" * 64)]:
            self.meta.write_text(original.replace(before, after))
            with self.subTest(after=after), self.assertRaisesRegex(ValueError, "disagrees"):
                self.capture()
            self.assertFalse(self.lock.exists())


if __name__ == "__main__":
    unittest.main()
