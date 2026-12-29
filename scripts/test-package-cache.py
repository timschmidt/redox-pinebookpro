#!/usr/bin/env python3
"""Exercise Cookbook's local package source using a previous minimal build."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent
TARGET = "aarch64-unknown-redox"


def check(redox):
    remote = redox / "build/remotes"
    index = remote / f"repo_static.redox-os.org_{TARGET}.toml"
    if not index.is_file():
        index = remote / f"{TARGET}_repo.toml"
    key = remote / "pub_key_static.redox-os.org.toml"
    netdb = redox / "recipes/core/netdb"
    source = netdb / "target" / TARGET
    other = redox / "recipes/archives/bzip2/target" / TARGET
    repo = redox / "target/release/repo"
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        for case in ("success", "missing", "different-metadata", "different-package", "no-index"):
            work = root / case
            cache = work / "packages"
            packages = cache / TARGET
            packages.mkdir(parents=True)
            shutil.copyfile(key, cache / "id_ed25519.pub.toml")
            if case != "no-index":
                shutil.copyfile(index, packages / "repo.toml")
            metadata = other if case == "different-metadata" else source
            shutil.copyfile(metadata / "source.toml", packages / "netdb.toml")
            if case != "missing":
                archive = other if case == "different-package" else source
                shutil.copyfile(archive / "source.pkgar", packages / "netdb.pkgar")
            recipe = work / "recipes/core/netdb"
            recipe.mkdir(parents=True)
            shutil.copyfile(netdb / "recipe.toml", recipe / "recipe.toml")
            (work / "profile.toml").write_text("[packages]\nnetdb = {}\n")
            (work / "cookbook.toml").write_text("[cook]\ntui = false\n")
            result = subprocess.run(
                [repo, "cook", "--filesystem=profile.toml", "--repo-binary"], cwd=work,
                env=dict(os.environ, TARGET=TARGET, COOKBOOK_OFFLINE="true",
                         COOKBOOK_BINARY_REPO=str(cache), COOKBOOK_LOGS="false"),
                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
            )
            target = recipe / "target" / TARGET
            if case == "success":
                ok = result.returncode == 0 and (target / "stage/etc/services").stat().st_size > 0
            else:
                expected = {"missing": "netdb.pkgar", "different-metadata": "Metadata for netdb",
                            "different-package": "does not match", "no-index": "repo.toml"}
                ok = (result.returncode != 0 and expected[case] in result.stdout
                      and not (target / "source.pkgar").exists()
                      and not (target / "stage").exists())
            if not ok or "panicked" in result.stdout or "Downloading" in result.stdout:
                raise RuntimeError(f"{case} returned {result.returncode}\n{result.stdout}")
            print("PASS", case)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--redox", type=Path, default=ROOT / "redox")
    check(parser.parse_args().redox.resolve())
