#!/usr/bin/env python3
"""Build both versions of the pkgar reader and compare a signed libxcb extraction."""
import argparse
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile

from image_inputs import KEY, PKG, ROOT, read_lock, sha256, verify_file


def tree(path):
    files = {}
    for entry in path.rglob("*"):
        mode = entry.lstat().st_mode
        if stat.S_ISLNK(mode):
            value = os.readlink(entry)
        elif stat.S_ISDIR(mode):
            value = None
        elif stat.S_ISREG(mode):
            value = sha256(entry)
        else:
            raise ValueError(f"Unexpected file type at {entry}")
        files[entry.relative_to(path)] = mode, value
    if not files:
        raise ValueError("Empty package")
    return files


def compare(cache):
    lock = read_lock(ROOT / "inputs/redox")
    name = f"{PKG}/libxcb.pkgar"
    for rel in (KEY, name):
        verify_file(cache / rel, lock[rel])
    patch = ROOT / "upstream/downstream/pkgutils/001-size-entry-dictionaries.patch"
    with tempfile.TemporaryDirectory() as directory:
        directory = Path(directory)
        outputs = {}
        results = {}
        for label in ("original", "patched"):
            source = directory / label
            shutil.copytree(ROOT / "sources/pkgutils", source, symlinks=True)
            if label == "original":
                subprocess.run(["git", "apply", "--no-index", "--reverse", patch],
                               cwd=source, check=True)
            subprocess.run(["cargo", "build", "--release", "--locked", "--quiet", "-p", "pkgar",
                            "--features", "cli", "--bin", "pkgar", "--target-dir", source / "target"],
                           cwd=source, check=True)
            dest = source / "extracted"
            dest.mkdir()
            metrics = source / "stats"
            subprocess.run(["/usr/bin/time", "-f", "%e %M", "-o", metrics,
                            source / "target/release/pkgar", "--pkey", cache / KEY,
                            "--archive", cache / name, "extract", dest],
                           env=dict(os.environ, LC_ALL="C"), check=True)
            seconds, kib = metrics.read_text().split()
            outputs[label] = tree(dest)
            results[label] = {"wall_seconds": float(seconds), "peak_rss_kib": int(kib)}
        if outputs["original"] != outputs["patched"]:
            raise ValueError("Contents, permissions, file types or symlink targets changed")
        results["archive_sha256"] = lock[name]
        results["matching_entries"] = len(outputs["original"])
        return results


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache", type=Path, default=ROOT / ".build/image-inputs")
    args = parser.parse_args()
    try:
        print(json.dumps(compare(args.cache.resolve()), indent=2))
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f"compare-pkgar: {exc}\n")
