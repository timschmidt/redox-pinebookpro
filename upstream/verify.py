#!/usr/bin/env python3
"""Replay a series against local Git objects without changing the input repository."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile


def verify(folder, repo):
    manifest = json.loads((folder / "series.json").read_text())
    patches = [entry["file"] for entry in manifest["patches"]]
    if sorted(patches) != sorted(p.name for p in folder.glob("*.patch")) or not patches:
        raise ValueError(f"{folder}: incomplete or duplicate patch list")
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(["git", "init", "-q", tmp], check=True)
        env = os.environ.copy()
        if manifest["base"]:
            if not re.fullmatch("[0-9a-f]{40}", manifest["base"]):
                raise ValueError("Expected a full base commit")
            objects = subprocess.check_output(
                ["git", "-C", repo, "rev-parse", "--path-format=absolute", "--git-path", "objects"],
                text=True,
            ).strip()
            env["GIT_ALTERNATE_OBJECT_DIRECTORIES"] = objects

        def git(*args, data=None):
            return subprocess.check_output(["git", "-C", tmp, *args], env=env, input=data).strip()

        git("read-tree", manifest["base"] or "--empty")
        for name in patches:
            raw = (folder / name).read_bytes()
            if any(token in raw for token in (b"/run/media/tim/", b"/home/tim/", b"file:///", b"@PBP_ROOT@")):
                raise ValueError(f"{name}: local build path")
            if raw.startswith(b"From "):
                git("mailinfo", "message", "diff", data=raw)
                raw = (Path(tmp) / "diff").read_bytes()
            git("apply", "--cached", "--whitespace=nowarn", "-", data=raw)
        result = git("write-tree").decode()
        if result != manifest["tree"]:
            raise ValueError(f"{folder}: unexpected result tree {result}")
        print(f"{folder}: {len(patches)} patches verified, tree {result}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("series", type=Path)
    parser.add_argument("repository", type=Path, help="local Git checkout containing the recorded base")
    args = parser.parse_args()
    verify(args.series, args.repository)
