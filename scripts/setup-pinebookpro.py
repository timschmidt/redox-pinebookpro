#!/usr/bin/env python3
"""Materialize the vendored Pinebook Pro forks as local Cookbook Git origins."""
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
SOURCES = ROOT / "sources"


def git(repo, *args):
    # Cookbook and Cargo record the synthetic origin IDs. A fixed epoch
    # identifies a snapshot, independent of the builder and wall clock.
    env = os.environ.copy()
    for role in ("AUTHOR", "COMMITTER"):
        env[f"GIT_{role}_NAME"] = "Pinebook Pro"
        env[f"GIT_{role}_EMAIL"] = "build@localhost"
        env[f"GIT_{role}_DATE"] = "@946684800 +0000"
    return subprocess.check_output(
        ["git", "-C", repo, "-c", "core.autocrlf=false", *args], env=env, text=True
    ).strip()


def setup(root):
    if not re.fullmatch(r"[/a-zA-Z0-9_.-]+", str(root)):
        sys.exit("Use a simple absolute build path without spaces or shell metacharacters.")
    revisions = json.loads((SOURCES / "revisions.json").read_text())
    # Both relibc submodules are already expanded in the snapshot.
    names = [name for name in revisions if "/" not in name]
    for name in names:
        if os.path.lexists(root / name):
            sys.exit(f"Refusing to replace {root / name}. Use a fresh checkout or destination.")

    # Cargo.lock refers to the local dependency commits. Create those first.
    dependencies = {"extrautils": "filetime-0.2.24", "uutils-procps": "sysinfo"}
    for name in sorted(names, key=lambda n: n in dependencies):
        repo = root / name
        shutil.copytree(SOURCES / name, repo, symlinks=True)
        if name == "redox":
            templates = [*repo.glob("recipes/**/recipe.toml"), *repo.glob("recipes/**/*.patch")]
        elif name in dependencies:
            templates = [repo / "Cargo.toml", repo / "Cargo.lock"]
        else:
            templates = []
        for path in templates:
            data = path.read_bytes()
            if b"@PBP_ROOT@" in data:
                data = data.replace(b"@PBP_ROOT@", bytes(root))
                if path.name == "Cargo.lock":
                    dep = dependencies[name]
                    data = data.replace(revisions[dep]["revision"].encode(),
                                        git(root / dep, "rev-parse", "HEAD").encode())
                path.write_bytes(data)

        git(repo, "init", "--object-format=sha1", "-q", "-b", revisions[name]["branch"])
        git(repo, "add", "-f", ".")
        git(repo, "commit", "-q", "--no-gpg-sign", "-m", f"Snapshot of {name} {revisions[name]['revision']}")

    tools = root / ".build/bin"
    tools.mkdir(parents=True, exist_ok=True)
    if Path("/usr/bin/wget").exists() and not (tools / "wget").exists():
        shutil.copy2(ROOT / "scripts/host-bin/wget", tools)
    for tool in ["ar", "gcc", "g++", "nm", "objcopy", "objdump", "ranlib", "readelf", "strip", "yasm"]:
        alias = "nasm" if tool == "yasm" else "x86_64-linux-gnu-" + tool
        # A ccache shim on PATH looks for the prefixed compiler again.
        binary = shutil.which(tool, path=os.defpath) or shutil.which(tool)
        if binary and not shutil.which(alias) and not os.path.lexists(tools / alias):
            (tools / alias).symlink_to(binary)
    print(f"Sources ready in {root}. Build from {root / 'redox'}.")


if __name__ == "__main__":
    if len(sys.argv) > 2:
        sys.exit("usage: setup-pinebookpro.py [destination]")
    setup(Path(sys.argv[1]).resolve() if len(sys.argv) == 2 else ROOT)
