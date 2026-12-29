#!/usr/bin/env python3
"""Capture or prepare Redox binary dependencies for the Pinebook Pro images.

The lock contains the target package index, public package key and SHA-256
hashes of each downloaded file. The cache is portable and contains no
builder-generated keys, target builds, environment or private configuration.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
HOST = "x86_64-unknown-linux-gnu"
TARGET = "aarch64-unknown-redox"
SERVER = "static.redox-os.org"
TOOLS = ("clang-install.tar.gz", "gcc-install.tar.gz", "rust-install.tar.gz")
PROFILES = ("minimal", "desktop", "full")
PREFIX = f"toolchain/{HOST}/{TARGET}"
PKG = f"pkg/{TARGET}"
KEY = "pkg/id_ed25519.pub.toml"
INDEX = f"{PKG}/repo.toml"
METADATA = {KEY, INDEX}
REQUIRED = METADATA | {f"{PREFIX}/{name}" for name in TOOLS}
NAME = re.compile(r"[a-zA-Z0-9_][a-zA-Z0-9_+.-]*")
HASH = re.compile(r"[a-f0-9]{64}")


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def validate_files(files):
    if not isinstance(files, dict) or not files.keys() >= REQUIRED:
        raise ValueError("Expected a complete Redox compiler set, index and public key")
    names = set()
    for rel, digest in files.items():
        if not isinstance(digest, str) or not HASH.fullmatch(digest):
            raise ValueError(f"Invalid SHA-256 for {rel}")
        if rel in REQUIRED:
            continue
        prefix, _, filename = rel.rpartition("/")
        name, _, ext = filename.rpartition(".")
        if (prefix != PKG or not NAME.fullmatch(name) or name == "repo"
                or ext not in ("toml", "pkgar")):
            raise ValueError(f"Invalid package cache location {rel}")
        names.add(name)
    for name in names:
        if not {f"{PKG}/{name}.toml", f"{PKG}/{name}.pkgar"} <= files.keys():
            raise ValueError(f"Incomplete package pair for {name}")
    if not names:
        raise ValueError("No binary packages in the input set")
    return sorted(names)


def read_lock(directory):
    return json.loads((directory / "sha256.json").read_text())


def check_package(index, name, metadata, archive):
    meta = tomllib.loads(metadata.read_text())
    if (meta.get("name") != name or meta.get("target") != TARGET
            or not isinstance(meta.get("blake3"), str) or not HASH.fullmatch(meta["blake3"])
            or meta["blake3"] != index["packages"].get(name)
            or type(meta.get("network_size")) is not int
            or meta.get("network_size") != archive.stat().st_size):
        raise ValueError(f"{name} disagrees with the selected Redox index or archive")


def within(directory, relative):
    if Path(relative).is_absolute() or ".." in Path(relative).parts:
        raise ValueError(f"Invalid relative path {relative}")
    path = directory / relative
    while path != directory:
        if path.is_symlink():
            raise ValueError(f"Unexpected symlink in input path {path}")
        path = path.parent
    return directory / relative


def check_cache(cache, files):
    """A local Cookbook repository must serve only the selected packages."""
    directory = within(cache, PKG)
    if directory.is_dir():
        for path in directory.iterdir():
            if f"{PKG}/{path.name}" not in files:
                raise ValueError(f"Unlisted entry in package cache {path}")


def verify_file(path, expected):
    if path.is_symlink() or not path.is_file() or sha256(path) != expected:
        raise ValueError(f"Missing or mismatched input {path} (expected {expected})")


def stage(dest, digest, *, source=None, remote=None):
    """Publish verified bytes atomically, never replace an existing input."""
    if os.path.lexists(dest):
        verify_file(dest, digest)
        return
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=dest.parent) as scratch:
        partial = Path(scratch) / "download"
        if source is not None:
            shutil.copyfile(source, partial)
        elif remote is not None:
            subprocess.run(["curl", "--fail", "--silent", "--show-error", "--location",
                            "--proto", "=https", "--retry", "3", "--output", partial,
                            f"https://{SERVER}/{remote}"], check=True)
        else:
            raise ValueError(f"Missing offline input {dest}")
        verify_file(partial, digest)
        try:
            os.link(partial, dest)
        except FileExistsError:
            verify_file(dest, digest)


def repository(redox, binary_repo=None):
    if binary_repo is not None:
        return binary_repo / TARGET / "repo.toml", binary_repo / "id_ed25519.pub.toml"
    remotes = redox / "build/remotes"
    index = remotes / f"repo_{SERVER}_{TARGET}.toml"
    if not index.is_file():
        index = remotes / f"{TARGET}_repo.toml"  # older Cookbook
    return index, remotes / f"pub_key_{SERVER}.toml"


def collect(redox, binary_repo=None):
    """Only take binary sources selected by Cookbook, never our signed outputs."""
    index, key = repository(redox, binary_repo)
    files = {INDEX: index, KEY: key}
    for name in TOOLS:
        files[f"{PREFIX}/{name}"] = redox / "prefix" / TARGET / name
    repo = tomllib.loads(index.read_text())
    # Enumerate only the tracked recipes, never an arbitrary downloaded
    # source tree that happens to contain a file called source.pkgar.
    recipes = ROOT / "sources/redox/recipes"
    for recipe in recipes.rglob("recipe.toml"):
        path = redox / "recipes" / recipe.parent.relative_to(recipes) / "target" / TARGET
        for archive in path.glob("source*.pkgar"):
            suffix = archive.stem.removeprefix("source")
            if suffix and not suffix.startswith("."):
                continue
            name = recipe.parent.name + suffix
            if not NAME.fullmatch(name):
                raise ValueError(f"Invalid package name {name}")
            metadata = archive.with_suffix(".toml")
            check_package(repo, name, metadata, archive)
            for ext, src in (("pkgar", archive), ("toml", metadata)):
                rel = f"{PKG}/{name}.{ext}"
                if rel in files and not os.path.samefile(files[rel], src):
                    raise ValueError(f"Multiple inputs for {name}")
                files[rel] = src
    return files


def capture(redox, directory, cache, binary_repo=None):
    if os.path.lexists(directory):
        raise ValueError("Capture into a new lock directory and review it before replacing a lock")
    sources = collect(redox, binary_repo)
    for src in sources.values():
        if src.is_symlink() or not src.is_file():
            raise ValueError(f"Expected a regular input file at {src}")
    files = {rel: sha256(path) for rel, path in sorted(sources.items())}
    names = validate_files(files)
    check_cache(cache, files)
    for rel, digest in files.items():
        stage(within(cache, rel), digest, source=sources[rel])
    directory.mkdir(parents=True)
    for rel in sorted(METADATA):
        stage(directory / Path(rel).name, files[rel], source=cache / rel)
    (directory / "sha256.json").write_text(json.dumps(files, indent=2) + "\n")
    print(f"Saved {len(names)} packages and {len(TOOLS)} compilers in {cache}")
    print(f"Review the lock in {directory}")


def select_packages(redox, cache, profiles, available):
    """Use Cookbook's own dependency resolution, including all split archives."""
    repo = redox / "target/release/repo"
    if not repo.is_file():
        raise ValueError("Run make build/fstools.tag in the Redox tree before selecting profiles")
    selected = set()
    for profile in profiles:
        result = subprocess.run(
            [repo.resolve(), "cook-list", f"--filesystem=config/aarch64/pinebookpro/{profile}.toml",
             "--repo-binary", "--with-package-deps", "--display=binaries"],
            env=dict(os.environ, TARGET=TARGET, COOKBOOK_BINARY_REPO=str(cache.resolve() / "pkg"),
                     COOKBOOK_VERBOSE="false", COOKBOOK_OFFLINE="true", COOKBOOK_LOGS="false"),
            cwd=redox, text=True, stdout=subprocess.PIPE, check=True)
        names = result.stdout.splitlines()
        missing = set(names).difference(available)
        if missing:
            raise ValueError(f"{profile} needs unlocked inputs: {', '.join(sorted(missing))}")
        if not names or len(names) != len(set(names)):
            raise ValueError(f"Empty or duplicate package selection for {profile}")
        print(f"{profile} needs {len(names)} binary packages")
        selected.update(names)
    if set(profiles) == set(PROFILES) and selected != set(available):
        unused = set(available).difference(selected)
        raise ValueError(f"Unused package inputs: {', '.join(sorted(unused))}")
    return sorted(selected)


def prepare(directory, cache, redox=None, offline=False, profiles=()):
    files = read_lock(directory)
    names = validate_files(files)
    check_cache(cache, files)
    if redox is not None and not (redox / "mk/prefix.mk").is_file():
        raise ValueError(f"Generate the Redox checkout before populating {redox}")
    for rel in sorted(METADATA):
        original = directory / Path(rel).name
        verify_file(original, files[rel])
        path = within(cache, rel)
        if redox is None:
            verify_file(path, files[rel])
        else:
            stage(path, files[rel], source=original)
    if profiles:
        names = select_packages(redox, cache, profiles, names)
    selected = REQUIRED | {f"{PKG}/{name}.{ext}" for name in names for ext in ("toml", "pkgar")}
    for rel in sorted(selected - METADATA):
        path = within(cache, rel)
        if offline or redox is None:
            verify_file(path, files[rel])
        else:
            stage(path, files[rel], remote=rel)
    repo = tomllib.loads((cache / INDEX).read_text())
    for name in names:
        stem = cache / PKG / name
        check_package(repo, name, Path(f"{stem}.toml"), Path(f"{stem}.pkgar"))
    if redox is not None:
        for name in TOOLS:
            dest = within(redox, f"prefix/{TARGET}/{name}")
            rel = f"{PREFIX}/{name}"
            stage(dest, files[rel], source=cache / rel)
    print(f"Verified {len(names)} packages and {len(TOOLS)} compilers")
    print(f"COOKBOOK_BINARY_REPO={cache / 'pkg'}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("capture", "prepare", "verify"))
    parser.add_argument("--lock", type=Path, default=ROOT / "inputs/redox")
    parser.add_argument("--cache", type=Path, default=ROOT / ".build/image-inputs")
    parser.add_argument("--redox", type=Path, default=ROOT / "redox")
    parser.add_argument("--binary-repo", type=Path, default=os.getenv("COOKBOOK_BINARY_REPO") or None,
                        help="local package source used during the build being captured")
    parser.add_argument("--offline", action="store_true",
                        help="use only saved Redox package and compiler inputs")
    parser.add_argument("--profile", action="append", choices=PROFILES,
                        help="prepare only the packages needed by this profile, repeatable. "
                             "Requires the built Cookbook repo tool")
    args = parser.parse_args()
    if args.profile and args.command != "prepare":
        parser.error("--profile requires prepare")
    try:
        if args.command == "capture":
            capture(args.redox.resolve(), args.lock, args.cache.resolve(), args.binary_repo)
        else:
            verify = args.command == "verify"
            prepare(args.lock, args.cache.resolve(), None if verify else args.redox.resolve(),
                    offline=verify or args.offline, profiles=args.profile)
    except (OSError, KeyError, ValueError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f"image_inputs: {exc}\n")


if __name__ == "__main__":
    main()
