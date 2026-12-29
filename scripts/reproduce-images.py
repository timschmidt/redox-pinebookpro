#!/usr/bin/env python3
"""Build and verify persistent Pinebook Pro disks in a new working directory."""
import argparse
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from image_inputs import PROFILES, ROOT, sha256, verify_file

SCRIPTS = ROOT / "scripts"
STATE = "pinebook-build.json"
IMAGE = "build/aarch64/{}/harddrive.img"


def snapshot(root):
    """Identify input bytes, executable bits and symlink destinations in Git exports too."""
    paths = [root / "scripts" / name for name in (
        "setup-pinebookpro.py", "host-bin/wget", "build-host-tools.sh",
        "build-autoconf-2.69.sh", "host-archive.sh", "image_inputs.py",
    )]
    for subdir in ("sources", "inputs/redox", "inputs/gnu-config"):
        paths.extend((root / subdir).rglob("*"))
    digest = hashlib.sha256()
    for path in sorted(paths):
        if path.is_symlink():
            content = b"link " + os.fsencode(os.readlink(path))
        elif path.is_dir():
            continue
        else:
            mode = b"x " if path.stat().st_mode & 0o111 else b"- "
            content = mode + sha256(path).encode()
        digest.update(os.fsencode(path.relative_to(root)) + b"\0" + content + b"\0")
    return digest.hexdigest()


def origins(work):
    heads = {}
    for name in json.loads((ROOT / "sources/revisions.json").read_text()):
        if "/" in name:
            continue
        path = work / name
        if not (path / ".git").is_dir():
            raise ValueError(f"Missing generated Git origin {path}")
        git = ["git", "-C", path]
        if subprocess.check_output(git + ["status", "--porcelain", "--untracked-files=no"]):
            raise ValueError(f"Tracked files changed in generated origin {path}")
        heads[name] = subprocess.check_output(git + ["rev-parse", "HEAD"], text=True).strip()
    return heads


def save(path, value):
    partial = path.with_suffix(".partial")
    partial.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")
    partial.replace(path)


@contextmanager
def workspace(work, resume):
    if not re.fullmatch(r"[/a-zA-Z0-9_.-]+", str(work)):
        raise ValueError("Use a simple build path without spaces or shell metacharacters")
    if work.is_relative_to(ROOT / "sources"):
        raise ValueError("Keep the build outside the tracked source snapshots")
    if not resume:
        work.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd = os.open(work, os.O_DIRECTORY | os.O_RDONLY)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as exc:
            raise ValueError(f"Another builder is using {work}") from exc
        if resume:
            if not (work / STATE).is_file():
                raise ValueError(f"No completed setup in {work}")
        elif any(work.iterdir()):
            raise ValueError(f"Use an empty directory or resume a previous run in {work}")
        yield
    finally:
        os.close(fd)


def environment(work, cache):
    env = os.environ.copy()
    for key in list(env):
        if key.startswith(("COOKBOOK_", "REDOXER_", "CARGO_PROFILE_")) or key in (
            "TARGET", "ARCH", "BOARD", "CONFIG_NAME", "RUSTUP_TOOLCHAIN", "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET", "MAKEFLAGS",
            "GOROOT_BOOTSTRAP", "GOROOT", "GOFLAGS", "GOEXPERIMENT",
        ):
            del env[key]
    tools = work / ".build"
    env["CARGO_HOME"] = str(tools / "cargo-home")
    env["COOKBOOK_BINARY_REPO"] = str(cache / "pkg")
    env["COOKBOOK_CONFIG_SUB"] = str(ROOT / "inputs/gnu-config/config.sub")
    # Image reproduction uses the finished stages and packages. Discard
    # per-recipe objects and extracted dependency copies as we go.
    env["COOKBOOK_CLEAN_TARGET"] = "true"
    env["PATH"] = str(tools / "bin") + os.pathsep + env["PATH"]
    env["ACLOCAL_PATH"] = str(tools / "share/aclocal")
    if os.getenv("ACLOCAL_PATH"):
        env["ACLOCAL_PATH"] += os.pathsep + os.environ["ACLOCAL_PATH"]
    return env


def run(log, command, cwd, env):
    print(f"Running {log.stem}  ({log})", flush=True)
    if log.exists():
        # Keep prior logs separate from the current installer selection.
        with tempfile.NamedTemporaryFile(dir=log.parent, prefix=f"{log.name}.previous-",
                                         delete=False) as prev:
            log.replace(prev.name)
    with log.open("xb") as output:
        result = subprocess.run(command, cwd=cwd, env=env, stdout=output, stderr=subprocess.STDOUT)
    if result.returncode:
        raise ValueError(f"{log.stem} exited with {result.returncode}, see {log}")


def artifacts(work, profile, captured):
    paths = [work / "redox" / IMAGE.format(profile), work / "evidence" / f"{profile}.log"]
    if captured:
        paths.extend(work / "evidence" / profile / name for name in ("inputs.json", "result.json"))
    return paths


def verify_progress(work, profiles, state):
    completed = state["complete"]
    if completed != profiles[:len(completed)]:
        raise ValueError("Inconsistent completed profile sequence")
    pending = state["pending"]
    if pending and profiles[len(completed):len(completed) + 1] != [pending]:
        raise ValueError("Unexpected pending profile")
    for name in completed + ([pending] if pending else []):
        paths = artifacts(work, name, name in completed)
        for path in paths:
            verify_file(path, state["files"][str(path.relative_to(work))])


def build(args, qemu):
    work = args.work
    redox = work / "redox"
    evidence = work / "evidence"
    state_file = work / STATE
    env = environment(work, args.cache)
    selection = list(PROFILES) if args.all else [p for p in PROFILES if p in (args.profile or [])]
    identity = dict(work=str(work), snapshot=snapshot(ROOT),
                    firmware_sha256=sha256(args.firmware),
                    package_lock_sha256=sha256(ROOT / "inputs/redox/sha256.json"))
    if args.resume:
        state = json.loads(state_file.read_text())
        profiles = state["profiles"]
        if (state["identity"] != identity
                or profiles != [p for p in PROFILES if p in profiles]
                or not profiles or origins(work) != state["origins"]):
            raise ValueError("Changed build inputs, profiles or generated origins. Use a new directory.")
        verify_progress(work, profiles, state)
        if selection and selection != profiles:
            if state["pending"] or state["complete"] != profiles:
                raise ValueError("Finish the current selection before adding profiles.")
            if selection[:len(profiles)] != profiles:
                raise ValueError("Resume can only append profiles in minimal, desktop, full order.")
            profiles = selection
            state["profiles"] = profiles
            save(state_file, state)
    else:
        profiles = selection or ["minimal"]
        evidence.mkdir(mode=0o700)
        run(evidence / "setup.log", [sys.executable, SCRIPTS / "setup-pinebookpro.py", work],
            ROOT, env)
        state = dict(identity=identity, profiles=profiles, origins=origins(work),
                     complete=[], pending=None, files={})
        save(state_file, state)

    if state["complete"] != profiles:
        if "full" in profiles:
            run(evidence / "host-tools.log", [SCRIPTS / "build-host-tools.sh", work], ROOT, env)
        run(evidence / "cookbook.log", ["make", "build/fstools.tag", "CONFIG_NAME=minimal"],
            redox, env)
        prepare = [sys.executable, SCRIPTS / "image_inputs.py", "prepare", "--cache", args.cache,
                   "--redox", redox]
        if args.offline_inputs:
            prepare.append("--offline")
        for profile in profiles:
            prepare.extend(["--profile", profile])
        run(evidence / "inputs.log", prepare, ROOT, env)

    record = [sys.executable, SCRIPTS / "record-images.py", "--redox", redox, evidence]
    for profile in profiles[len(state["complete"]):]:
        disk, log = artifacts(work, profile, False)
        if state["pending"] is None:
            run(log, ["make", "-W", f"config/aarch64/pinebookpro/{profile}.toml",
                      IMAGE.format(profile), f"CONFIG_NAME={profile}"], redox, env)
            state["pending"] = profile
            for path in (disk, log):
                state["files"][str(path.relative_to(work))] = sha256(path)
            save(state_file, state)

        run(evidence / f"boot-{profile}.log",
            [sys.executable, SCRIPTS / "test-redox-qemu.py", "--qemu", qemu,
             "--firmware", args.firmware, "--cpus", "6", "--package-test",
             "--image", disk, "--output", evidence / profile, "--seconds", str(args.seconds)],
            ROOT, env)
        run(evidence / f"capture-{profile}.log", record + ["--capture", profile], ROOT, env)
        capture = json.loads((evidence / profile / "inputs.json").read_text())
        if not capture["image"].get("guest_inventory_verified"):
            raise ValueError(f"{profile} has no verified package inventory")
        verify_file(disk, state["files"][str(disk.relative_to(work))])
        for path in artifacts(work, profile, True)[2:]:
            state["files"][str(path.relative_to(work))] = sha256(path)
        state["complete"].append(profile)
        state["pending"] = None
        save(state_file, state)
        print(f"Verified {disk}", flush=True)

    if profiles == list(PROFILES):
        run(evidence / "inventory.log", record, ROOT, env)
    print(f"Verified {', '.join(profiles)}. Evidence in {evidence}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--work", type=Path, required=True, help="new or empty working directory")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--profile", choices=PROFILES, action="append",
                       help="profile to build, repeatable (default minimal)")
    group.add_argument("--all", action="store_true", help="minimal, desktop and full in order")
    parser.add_argument("--resume", action="store_true", help="continue a build or append profiles to a completed selection")
    parser.add_argument("--cache", type=Path, default=ROOT / ".build/image-inputs")
    parser.add_argument("--offline-inputs", action="store_true",
                        help="use saved compiler and Redox package files. Sources still need network")
    parser.add_argument("--firmware", type=Path, required=True, help="AArch64 UEFI firmware")
    parser.add_argument("--qemu", default=os.getenv("QEMU_AARCH64", "qemu-system-aarch64"))
    parser.add_argument("--seconds", type=int, default=180, help="boot timeout per image")
    args = parser.parse_args()
    args.work, args.firmware, args.cache = (p.resolve() for p in (args.work, args.firmware, args.cache))
    if not args.firmware.is_file() or args.seconds < 1:
        parser.error("Expected an AArch64 firmware file and positive boot timeout")
    qemu = shutil.which(args.qemu)
    if not qemu:
        parser.error("Supply --qemu or install qemu-system-aarch64")
    for tool in ("git", "make", "cargo", "mcopy", "sfdisk"):
        if not shutil.which(tool):
            parser.error(f"Missing host tool {tool}")
    try:
        with workspace(args.work, args.resume):
            build(args, Path(qemu).absolute())
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f"reproduce-images: {exc}\n")


if __name__ == "__main__":
    main()
