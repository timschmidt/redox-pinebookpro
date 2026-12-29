"""Exercise the public source tree in a new build directory without the network."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
SETUP = ROOT / "scripts/setup-pinebookpro.py"


def git(path, *args):
    return subprocess.check_output(["git", "-C", path, *args], text=True).strip()


class ImageSources(unittest.TestCase):
    def test_publishing_invalidates_image_inputs(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            repo = root / "repo/aarch64-unknown-redox"
            repo.mkdir(parents=True)
            (root / "prefix").mkdir()
            (root / "profile.toml").touch()
            (root / "Makefile").write_text(f"""TARGET = aarch64-unknown-redox
BUILD = build/minimal
REPO_TAG = $(BUILD)/repo.tag
FILESYSTEM_CONFIG = profile.toml
REPO_BIN = true
include {ROOT}/sources/redox/mk/repo.mk
image: $(REPO_TAG)
	@echo rebuilt >> builds
	@touch image
""")

            def build():
                subprocess.run(["make", "-s", "image"], cwd=root, check=True)
                return (root / "builds").read_text().splitlines()

            self.assertEqual(build(), ["rebuilt"])  # no index yet
            self.assertEqual(build(), ["rebuilt"])
            tag = root / "build/minimal/repo.tag"
            for file in (tag, root / "image"):
                os.utime(file, (10, 10))
            # Prefix and configuration predate both builds.
            for file in (root / "prefix", root / "profile.toml"):
                os.utime(file, (5, 5))
            self.assertEqual(build(), ["rebuilt"])
            (repo / "repo.toml").touch()
            self.assertEqual(build(), ["rebuilt", "rebuilt"])
            self.assertEqual(build(), ["rebuilt", "rebuilt"])

    def test_standalone_cargo_flags(self):
        # Exercise the actual make rule. Cargo ignores target flags whenever
        # RUSTFLAGS is set, including when the latter is an empty string.
        key = "CARGO_TARGET_AARCH64_UNKNOWN_REDOX_RUSTFLAGS"
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "bootstrap").mkdir()
            cargo = root / "cargo"
            cargo.write_text("""#!/bin/sh
case "$*" in
    */redox-slot/Cargo.toml) env > "$REPORT" ;;
esac
""")
            cargo.chmod(0o755)
            report = root / "flags"
            for target in (True, False):
                env = dict(PATH=os.environ["PATH"], REPORT=str(report))
                if target:
                    env["REDOXER_RUSTFLAGS_KEY"] = key
                active = key if target else "RUSTFLAGS"
                env[active] = "-Clink-arg=-lgcc"
                subprocess.run(["make", "-s", "-C", ROOT / "sources/base", "base",
                                f"CARGO={cargo}", "LINKER=ld", f"BUILD_DIR={root}",
                                f"SRC_DIR={root}"], env=env, check=True)
                flags = dict(line.split("=", 1) for line in report.read_text().splitlines())
                self.assertEqual(flags[active], '-Clink-arg=-lgcc --cfg getrandom_backend="custom"')
                if target:
                    self.assertNotIn("RUSTFLAGS", flags)
                report.unlink()

    def test_alternate_initfs(self):
        with tempfile.TemporaryDirectory() as directory:
            core = Path(directory) / "recipes/core"
            server = core / "base/target/aarch64-unknown-redox/build/initfs/bin/redoxfs"
            recipe = core / "redoxfs/target/aarch64-unknown-redox/stage/usr/bin/redoxfs"
            for path in (server, recipe):
                path.parent.mkdir(parents=True)
                path.write_bytes(b"current")
            (core / "base/recipe.toml").touch()
            check = ROOT / "scripts/check-initfs.sh"
            subprocess.run([check], cwd=directory, check=True, capture_output=True)
            server.write_bytes(b"stale")
            result = subprocess.run([check], cwd=directory, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"differs", result.stderr)

    def test_fresh_setup(self):
        with tempfile.TemporaryDirectory() as directory:
            dest = Path(directory).resolve()
            subprocess.run([sys.executable, SETUP, dest], check=True)
            redox = dest / "redox"
            for compiler in ("gcc", "g++"):
                alias = dest / ".build/bin" / ("x86_64-linux-gnu-" + compiler)
                if alias.is_symlink():
                    subprocess.run([alias, "--version"], check=True, stdout=subprocess.DEVNULL)
            snapshots = json.loads((ROOT / "sources/revisions.json").read_text())
            pci = json.loads((ROOT / "upstream/external/pci_types/series.json").read_text())
            self.assertEqual(git(dest / "base", "rev-parse", "HEAD:drivers/pcid/pci_types"),
                             pci["tree"])
            for name, meta in snapshots.items():
                # These forks have path substitutions, expanded gitlinks or added locks.
                if name in {"redox", "extrautils", "uutils-procps", "relibc", "strace-redox"}:
                    continue
                parent, _, child = name.partition("/")
                self.assertEqual(git(dest / parent, "rev-parse", "HEAD:" + child),
                                 meta["tree"], name)

            full = tomllib.loads((redox / "config/aarch64/pinebookpro/full.toml").read_text())
            self.assertIn("BOARD=pinebookpro", (redox / ".config").read_text())
            self.assertIn("ARCH=aarch64", (redox / ".config").read_text())
            locks = tomllib.loads((redox / "cookbook.lock").read_text())["recipes"]
            for name in ("installer", "redoxfs", "profiled"):
                recipe = redox / "recipes/core" / name / "recipe.toml"
                self.assertEqual(tomllib.loads(recipe.read_text())["source"]["rev"],
                                 locks[name]["gitrev"])

            origins = set()
            for recipe in (redox / "recipes").rglob("recipe.toml"):
                if 'git = "/' not in recipe.read_text():
                    continue
                source = tomllib.loads(recipe.read_text())["source"]
                origin = Path(source["git"])
                self.assertEqual(origin.parent, dest)
                self.assertEqual(source["branch"], git(origin, "branch", "--show-current"))
                self.assertEqual(full["packages"][recipe.parent.name], "source")
                origins.add(origin.name)
            self.assertEqual(origins, {n for n in snapshots if "/" not in n} -
                             {"redox", "filetime", "filetime-0.2.24", "libc", "sysinfo"})

            for fork, dep in (("extrautils", "filetime-0.2.24"), ("uutils-procps", "sysinfo")):
                url = (dest / dep).as_uri()
                self.assertIn(url, (dest / fork / "Cargo.toml").read_text())
                self.assertIn(url + "?branch=pinebookpro#" + git(dest / dep, "rev-parse", "HEAD"),
                              (dest / fork / "Cargo.lock").read_text())
            for patch in ("redox-preserve.patch", "redox-libc-termios.patch"):
                text = (redox / "recipes/core/uutils" / patch).read_text()
                self.assertIn((dest / "filetime").as_uri(), text)
            self.assertIn((dest / "libc").as_uri(), text)

            # Repeat at the same path with a different inherited Git identity.
            # Path substitutions deliberately affect trees in other directories.
            heads = {name: git(dest / name, "rev-parse", "HEAD")
                     for name in snapshots if "/" not in name}
            previous = dest / "previous"
            previous.mkdir()
            for name in heads:
                (dest / name).rename(previous / name)
            subprocess.run([sys.executable, SETUP, dest], check=True,
                           env=dict(os.environ, GIT_AUTHOR_NAME="Another builder",
                                    GIT_COMMITTER_DATE="@1700000000 -0500"))
            for name, head in heads.items():
                self.assertEqual(git(dest / name, "rev-parse", "HEAD"), head, name)

            repeat = subprocess.run([sys.executable, SETUP, dest], capture_output=True, text=True)
            self.assertNotEqual(repeat.returncode, 0)
            self.assertIn("Refusing to replace", repeat.stderr)


if __name__ == "__main__":
    unittest.main()
