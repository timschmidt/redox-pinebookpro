#!/usr/bin/env python3
"""Replay a series against local Git objects without changing the input repository."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile


def replay_environment():
    # In particular, do not inherit the index from a caller's Git hook.
    env = os.environ.copy()
    for name in subprocess.check_output(["git", "rev-parse", "--local-env-vars"],
                                        text=True).splitlines():
        env.pop(name, None)
    env["GIT_NO_LAZY_FETCH"] = "1"
    return env


def verify(folder, repo, *, mail=False):
    manifest = json.loads((folder / "series.json").read_text())
    patches = [entry["file"] for entry in manifest["patches"]]
    if sorted(patches) != sorted(p.name for p in folder.glob("*.patch")) or not patches:
        raise ValueError(f"{folder}: incomplete or duplicate patch list")
    with tempfile.TemporaryDirectory() as tmp:
        env = replay_environment()
        subprocess.run(["git", "init", "-q", "--template=", tmp], env=env, check=True)
        if manifest["base"]:
            if not re.fullmatch("[0-9a-f]{40}", manifest["base"]):
                raise ValueError("Expected a full base commit")
            objects = subprocess.check_output(
                ["git", "-C", repo, "rev-parse", "--path-format=absolute", "--git-path", "objects"],
                text=True, env=env,
            ).strip()
            env["GIT_ALTERNATE_OBJECT_DIRECTORIES"] = objects

        def git(*args, data=None):
            cmd = ["git", "-C", tmp, "-c", "core.hooksPath=/dev/null",
                   "-c", "commit.gpgsign=false", "-c", "user.name=Local replay",
                   "-c", "user.email=replay@example.invalid", *args]
            return subprocess.check_output(cmd, env=env, input=data).strip()

        if mail:
            if not manifest["base"]:
                raise ValueError(f"{folder}: mail replay requires a base commit")
            git("checkout", "-q", "--detach", manifest["base"])
        else:
            git("read-tree", manifest["base"] or "--empty")
        for name in patches:
            raw = (folder / name).read_bytes()
            if any(token in raw for token in (b"/run/media/tim/", b"/home/tim/", b"file:///", b"@PBP_ROOT@")):
                raise ValueError(f"{name}: local build path")
            if mail:
                if not raw.startswith(b"From "):
                    raise ValueError(f"{name}: expected a mail patch")
                git("am", "-q", "--whitespace=nowarn", data=raw)
                continue
            if raw.startswith(b"From "):
                git("mailinfo", "message", "diff", data=raw)
                raw = (Path(tmp) / "diff").read_bytes()
            git("apply", "--cached", "--whitespace=nowarn", "-", data=raw)
        result = (git("rev-parse", "HEAD^{tree}") if mail else git("write-tree")).decode()
        if result != manifest["tree"]:
            raise ValueError(f"{folder}: unexpected result tree {result}")
        print(f"{folder}: {len(patches)} patches verified, tree {result}")
    return len(patches)


def verify_all(root, repos, *, mail=False):
    for group in ("external", "downstream"):
        series = sorted(p for p in (root / group).iterdir()
                        if p.is_dir() and ((p / "series.json").exists() or any(p.glob("*.patch"))))
        if not series:
            raise ValueError(f"Missing series in {group}")
        count = sum(verify(p, repos / p.name, mail=mail and group == "external") for p in series)
        print(f"{group}: {len(series)} series, {count} patch files verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--all", action="store_true", help="use one checkout per series name")
    parser.add_argument("--mail", action="store_true",
                        help="use local git am for mail patches (external group with --all)")
    parser.add_argument("series", type=Path, nargs="?")
    parser.add_argument("repository", type=Path, help="local Git checkout containing the recorded base")
    args = parser.parse_args()
    if args.all == bool(args.series):
        parser.error("specify a series directory or --all")
    try:
        if args.all:
            verify_all(Path(__file__).resolve().parent, args.repository, mail=args.mail)
        else:
            verify(args.series, args.repository, mail=args.mail)
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f"verify: {exc}\n")
