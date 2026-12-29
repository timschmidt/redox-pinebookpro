"""Run the Cookbook fetch helpers on local inputs in disposable trees."""
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
REDOX = ROOT / "sources/redox"
CONFIG = ROOT / "inputs/gnu-config/config.sub"


class ExtraDownloads(unittest.TestCase):
    def test_host_tool_mirrors_verify_before_publication(self):
        shell = """
            source "$1"
            curl() {
                case "$*" in
                    *offline*) printf partial > "${!#}"; return 35 ;;
                    *damaged*) printf corrupt > "${!#}" ;;
                    *mirror*) printf original > "${!#}" ;;
                    *) return 22 ;;
                esac
            }
            shift
            fetch_host_archive "$@"
        """
        digest = hashlib.sha256(b"original").hexdigest()
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            archive = work / "tool.tar"

            def fetch(*urls):
                return subprocess.run(
                    ["bash", "-ec", shell, "test", ROOT / "scripts/host-archive.sh",
                     "https://offline/tool.tar", digest, *urls], cwd=tmp, capture_output=True)

            corrupt = "https://damaged/tool.tar"
            good = "https://mirror/tool.tar"
            self.assertNotEqual(fetch(corrupt).returncode, 0)
            self.assertEqual(list(work.iterdir()), [])
            self.assertEqual(fetch(corrupt, good).returncode, 0)
            self.assertEqual(list(work.iterdir()), [archive])
            self.assertEqual(archive.read_bytes(), b"original")
            self.assertEqual(fetch().returncode, 0)
            archive.write_bytes(b"modified")
            self.assertNotEqual(fetch(good).returncode, 0)
            self.assertEqual(archive.read_bytes(), b"modified")

    def test_recipe_cargo_locks_are_installed_before_fetch(self):
        names = {"cosmic-text", "glutin", "orbclient", "lci", "perg", "ferris-says",
                 "rust-cairo-demo", "rusty-rain", "simdjson-rs", "spinners", "taffy",
                 "rusty-checkers", "smallvil", "rsille", "winit"}
        locations = {path.parent.name: path for path in (REDOX / "recipes").rglob("recipe.toml")
                     if path.parent.name in names}
        self.assertEqual(locations.keys(), names)
        for name, recipe in locations.items():
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp:
                config = tomllib.loads(recipe.read_text())
                script = config["source"]["script"]
                lock, = recipe.parent.glob("*.lock")
                dep = Path(tmp) / lock.name
                data = lock.read_bytes()
                packages = tomllib.loads(data.decode())["package"]
                for pkg in packages:
                    source = pkg.get("source", "")
                    if source.startswith("registry+"):
                        self.assertRegex(pkg["checksum"], r"^[a-f0-9]{64}$")
                    elif source.startswith("git+"):
                        self.assertRegex(source, r"#[a-f0-9]{40}$")
                    self.assertNotIn("file://", source)
                source = Path(tmp) / "source"
                # Winit builds a member but resolves at the workspace root.
                subdir = "" if name == "winit" else config["build"].get("cargopath", "")
                dest = source / subdir / "Cargo.lock"
                dest.parent.mkdir(parents=True)
                for contents in [b"damaged", data]:
                    dep.write_bytes(contents)
                    proc = subprocess.run(["bash", "-ec", script], cwd=source, capture_output=True)
                    if contents != data:
                        self.assertNotEqual(proc.returncode, 0)
                        self.assertFalse(dest.exists())
                    else:
                        self.assertEqual(proc.returncode, 0, proc.stderr)
                        self.assertEqual(dest.read_bytes(), data)

    def test_bad_download_never_reaches_install_or_tar(self):
        for name, section, filename in (
            ("dev/composer", "build", "composer.phar"),
            ("wip/dev/lang/perl5", "source", "perl-cross-1.6.tar.gz"),
        ):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp:
                recipe = REDOX / "recipes" / name / "recipe.toml"
                script = tomllib.loads(recipe.read_text())[section]["script"]
                fake = """
                    curl() { echo partial >"$ARCHIVE"; }
                    install() { touch used; }
                    tar() { touch used; }
                """
                result = subprocess.run(
                    ["bash", "-e"], input=fake + script, cwd=tmp, text=True,
                    env=dict(os.environ, ARCHIVE=filename, COOKBOOK_STAGE=tmp, LC_ALL="C"),
                    capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{filename}: FAILED", result.stdout)
                self.assertFalse((Path(tmp) / "used").exists())

    def test_go_rechecks_cached_bootstrap_before_extracting(self):
        recipe = REDOX / "recipes/wip/dev/lang/go/recipe.toml"
        script = tomllib.loads(recipe.read_text())["build"]["script"]
        for host, arch in (("x86_64", "amd64"), ("aarch64", "arm64")):
            with self.subTest(host=host), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                for name in ("home", "target", "build"):
                    (root / name).mkdir()
                archive = root / "target" / f"go1.27.3.linux-{arch}.tar.gz"
                archive.write_text("incomplete")
                fake = """
                    rsync() { :; }
                    curl() { exit 88; }
                    tar() { touch used; exit 89; }
                """
                result = subprocess.run(
                    ["bash", "-e"], input=fake + script, cwd=root / "build", text=True,
                    env=dict(os.environ, HOME=str(root / "home"), GOROOT_BOOTSTRAP="",
                             COOKBOOK_BUILD=str(root / "build"), COOKBOOK_RECIPE=tmp,
                             COOKBOOK_HOST_TARGET=f"{host}-unknown-linux-gnu", LC_ALL="C"),
                    capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{archive.name}: FAILED", result.stdout)
                self.assertFalse(list((root / "home").iterdir()))
                self.assertFalse(list((root / "build").iterdir()))


class ConfigSub(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.work = Path(tmp.name)
        script = (REDOX / "src/cook/script.rs").read_text()
        self.preamble = script.split('SHARED_PRESCRIPT: &str = r#"', 1)[1].split('"#;', 1)[0]
        self.dest = self.work / "config.sub"
        self.host = self.work / "host"
        self.host.write_text("host copy\n")
        self.dest.symlink_to(self.host)

    def install(self, source):
        result = subprocess.run(
            ["bash", "-e"], input=self.preamble + '\nGNU_CONFIG_GET config.sub\n',
            cwd=self.work, text=True, env=dict(os.environ, COOKBOOK_CONFIG_SUB=str(source)),
            capture_output=True)
        self.assertEqual(self.host.read_text(), "host copy\n")
        self.assertFalse(list(self.work.glob("config.sub.*")))
        return result

    def test_local_copy_replaces_link_and_understands_redox(self):
        result = self.install(CONFIG)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.dest.is_symlink())
        self.assertEqual(self.dest.read_bytes(), CONFIG.read_bytes())
        self.assertEqual(subprocess.check_output([self.dest, "aarch64-redox"], text=True),
                         "aarch64-unknown-redox\n")

    def test_missing_or_mismatched_copy_preserves_link(self):
        for source in (self.host, self.work / "missing"):
            self.assertNotEqual(self.install(source).returncode, 0)
            self.assertTrue(self.dest.is_symlink())


if __name__ == "__main__":
    unittest.main()
