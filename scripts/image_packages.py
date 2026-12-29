"""Resolve boot files even after Cookbook has discarded extracted stages."""
from functools import cache
from pathlib import Path
import subprocess
import sys
import tempfile

from persistent_image import ROOT, sha256


@cache
def package_tool():
    target = ROOT / ".build/host-tools-target"
    subprocess.run(["cargo", "build", "--locked", "--release", "--quiet", "--target-dir", target,
                    "--manifest-path", ROOT / "tools/package-file/Cargo.toml"], check=True)
    return target / "release/pbp-package-file"


class RecipeFiles:
    def __init__(self, redox, target, scratch):
        self.redox = redox
        self.target = target
        self.scratch = scratch

    def directory(self, recipe):
        name = recipe.partition(".")[0]
        category = {"rk3399-dptx-firmware": "firmware", "brcmfmac43456-firmware": "firmware",
                    "libgcc": "libs", "openssl3": "libs", "orbutils": "gui",
                    "clang21": "dev", "llvm21": "dev", "lld21": "dev"}.get(name, "core")
        return self.redox / "recipes" / category / name / "target" / self.target

    def file(self, recipe, relative):
        directory = self.directory(recipe)
        # Split packages share their parent's recipe and signing key.
        _, dot, part = recipe.partition(".")
        stem = "stage" + dot + part
        stage = directory / stem / relative
        archive = directory / (stem + ".pkgar")
        if not archive.is_file():
            if not stage.is_file():
                raise ValueError(f"missing {stage} and {archive}")
            return stage

        # Verify with the public key from this build. Never follow paths
        # from an archive into the host filesystem.
        path = self.scratch / recipe / relative
        if not path.exists():
            path.parent.mkdir(parents=True, exist_ok=True)
            key = self.redox / "build/id_ed25519.pub.toml"
            with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as out:
                subprocess.run([package_tool(), key, archive, relative], stdout=out, check=True)
            verified = Path(out.name)
            if stage.is_file() and sha256(stage) != sha256(verified):
                raise ValueError(f"{stage} differs from {archive}")
            verified.replace(path)
        return path

    def check_initfs(self):
        base = self.directory("base")
        if (base / "stage.pkgar").is_file() or (base / "stage/usr/lib/boot/initfs").is_file():
            image = self.file("base", "usr/lib/boot/initfs")
            server = self.scratch / "initfs-redoxfs"
            with server.open("wb") as out:
                subprocess.run([package_tool(), image], stdout=out, check=True)
        else:
            # Also support checking the intermediate tree before packaging.
            server = base / "build/initfs/bin/redoxfs"
        actual = sha256(server)
        expected = sha256(self.file("redoxfs", "usr/bin/redoxfs"))
        if actual != expected:
            raise ValueError(f"initfs redoxfs {actual} differs from the recipe's {expected}. "
                             "Run 'make cr.base' and rebuild the image.")
        return actual


if __name__ == "__main__":
    try:
        with tempfile.TemporaryDirectory() as tmp:
            files = RecipeFiles(Path(sys.argv[1]), sys.argv[2], Path(tmp))
            print(f"check-initfs: initfs redoxfs matches the recipe ({files.check_initfs()})")
    except (OSError, ValueError, subprocess.CalledProcessError) as err:
        sys.exit(f"check-initfs: {err}")
