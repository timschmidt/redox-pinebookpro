#!/usr/bin/env python3
"""Exercise Cookbook's local package source using a previous minimal build."""
import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from image_inputs import TARGET, repository

ROOT = Path(__file__).resolve().parent.parent


def check(redox, binary_repo):
    index, key = repository(redox, binary_repo)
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
            env = dict(os.environ, TARGET=TARGET, COOKBOOK_OFFLINE="true",
                       COOKBOOK_BINARY_REPO=str(cache), COOKBOOK_LOGS="false")
            if case == "success":
                # Include a recipe that the index cannot supply. A normal fetch
                # would try to clone its source and fail in offline mode.
                local = work / "recipes/core/source-test"
                local.mkdir()
                shutil.copyfile(netdb / "recipe.toml", local / "recipe.toml")
                (work / "mixed.toml").write_text("[packages]\nsource-test = {}\nnetdb = {}\n")
                flags = ["--filesystem=mixed.toml", "--repo-binary", "--with-package-deps"]
                plan = subprocess.check_output(
                    [repo, "cook-list", "--display=binaries", *flags],
                    cwd=work, env=env, text=True)
                fetched = subprocess.check_output(
                    [repo, "fetch", "--only-binaries", *flags],
                    cwd=work, env=env, stderr=subprocess.STDOUT, text=True)
                if (plan.splitlines() != ["netdb"] or "Downloading" in fetched
                        or (local / "target").exists() or (local / "source").exists()
                        or not (recipe / "target" / TARGET / "source.pkgar").exists()):
                    raise RuntimeError(f"Unexpected binary selection {plan!r}\n{fetched}")
                print("PASS plan and prefetch")
            result = subprocess.run(
                [repo, "cook", "--filesystem=profile.toml", "--repo-binary"], cwd=work,
                env=env,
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
    parser.add_argument("--binary-repo", type=Path, default=os.getenv("COOKBOOK_BINARY_REPO") or None)
    args = parser.parse_args()
    check(args.redox.resolve(), args.binary_repo)
