#!/usr/bin/env python3
"""Vendor pinned Redox build dependencies without changing their lockfiles."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tomllib
from urllib.parse import parse_qs, urlsplit

ROOT = Path(__file__).resolve().parent.parent
BUILD = ROOT / ".build"
VENDOR = BUILD / "vendor"
FDT_REV = "8fa4388e056e48826e8898557a1c8600f9ee5d6a"
FDT_URL = "https://github.com/repnop/fdt.git"
BOOT_FDT_REV = "2fb1409edd1877c714a0aa36b6a7c5351004be54"
UEFI_REV = "26a499eeaf55d42fb24206830345e26fb8f5f835"
UEFI_URL = "https://gitlab.redox-os.org/redox-os/uefi.git"


def checksum_file(directory, package_checksum):
    files = {
        str(p.relative_to(directory)): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in directory.rglob("*")
        if p.is_file() and p.name != ".cargo-checksum.json"
    }
    (directory / ".cargo-checksum.json").write_text(
        json.dumps({"files": files, "package": package_checksum})
    )


def checkout(name, url, revision, offline):
    path = BUILD / name
    if not path.exists():
        if offline:
            raise SystemExit(f"Missing pinned checkout: {path}")
        subprocess.run(["git", "clone", url, str(path)], check=True)
        subprocess.run(["git", "-C", str(path), "checkout", "--detach", revision], check=True)
    actual = subprocess.check_output(["git", "-C", str(path), "rev-parse", "HEAD"], text=True).strip()
    if actual != revision or subprocess.check_output(
        ["git", "-C", str(path), "status", "--porcelain"], text=True
    ).strip():
        raise SystemExit(f"{path} must be an unmodified checkout at {revision}")
    return path


def vendor_git_package(source, dependency_url=None):
    text = (source / "Cargo.toml").read_text()
    package = tomllib.loads(text)["package"]
    destination = VENDOR / (package["name"] + "-" + package["version"])
    shutil.copytree(source, destination, ignore=shutil.ignore_patterns(".git", "target"), dirs_exist_ok=True)
    if dependency_url:
        # Keep siblings on the same git source so Cargo does not resolve a
        # second, incompatible registry instance of the UEFI types.
        text = re.sub(r'path\s*=\s*"\.\./uefi(?:_alloc)?"\s*,',
                      f'git = "{dependency_url}",', text)
        (destination / "Cargo.toml").write_text(text)
    checksum_file(destination, None)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--rust-sysroot", type=Path)
    parser.add_argument("--include-bootloader", action="store_true")
    parser.add_argument("--include-relibc", action="store_true",
                        help="also vendor the pinned .build/relibc source dependencies")
    args = parser.parse_args()
    if args.rust_sysroot:
        sysroot = args.rust_sysroot
    elif (BUILD / "toolchain/bin/rustc").exists():
        sysroot = BUILD / "toolchain"
    else:
        sysroot = Path(subprocess.check_output(
            ["rustup", "run", "nightly-2026-05-24", "rustc", "--print", "sysroot"],
            text=True,
        ).strip())
    VENDOR.mkdir(parents=True, exist_ok=True)
    locks = [ROOT / "kernel/Cargo.lock", sysroot / "lib/rustlib/src/rust/library/Cargo.lock"]
    if args.include_bootloader:
        locks.append(ROOT / "bootloader/Cargo.lock")
    if args.include_relibc:
        locks.append(BUILD / "relibc/Cargo.lock")
    packages = {}
    for lock in locks:
        for package in tomllib.loads(lock.read_text())["package"]:
            if package.get("source", "").startswith("registry+"):
                packages[(package["name"], package["version"])] = package
    for (name, version), package in packages.items():
        dirname = f"{name}-{version}"
        directory = VENDOR / dirname
        if (directory / ".cargo-checksum.json").exists():
            continue  # Cargo verifies the previously recorded file checksums.
        archive = BUILD / f"{dirname}.crate"
        if not archive.exists():
            cached = list((Path.home() / ".cargo/registry/cache").glob(f"*/{dirname}.crate"))
            if cached:
                shutil.copyfile(cached[0], archive)
            elif args.offline:
                raise SystemExit(f"Missing crate archive: {archive}")
            else:
                subprocess.run(["curl", "--fail", "--location", "--retry", "3",
                                f"https://static.crates.io/crates/{name}/{dirname}.crate",
                                "--output", str(archive)], check=True)
        if hashlib.sha256(archive.read_bytes()).hexdigest() != package["checksum"]:
            raise SystemExit(f"Checksum mismatch: {archive}")
        with tarfile.open(archive) as tar:
            if any(Path(m.name).parts[0] != dirname for m in tar.getmembers()):
                raise SystemExit(f"Unexpected crate archive layout: {archive}")
            tar.extractall(VENDOR, filter="data")
        checksum_file(directory, package["checksum"])

    vendor_git_package(checkout("fdt", FDT_URL, FDT_REV, args.offline))
    config = (
        '[source.crates-io]\nreplace-with = "local-vendor"\n'
        f'[source.fdt-upstream]\ngit = "{FDT_URL}"\nrev = "{FDT_REV}"\n'
        'replace-with = "local-vendor"\n[source.local-vendor]\n'
        f'directory = {json.dumps(str(VENDOR))}\n'
    )
    (BUILD / "offline.toml").write_text(config)
    if args.include_bootloader:
        vendor_git_package(checkout("fdt-bootloader", FDT_URL, BOOT_FDT_REV, args.offline))
        uefi = checkout("uefi", "https://github.com/redox-os/uefi.git", UEFI_REV, args.offline)
        for name in ("uefi", "uefi_alloc", "uefi_std"):
            vendor_git_package(uefi / "crates" / name, UEFI_URL)
        config += (
            f'\n[source.fdt-bootloader]\ngit = "{FDT_URL}"\nrev = "{BOOT_FDT_REV}"\n'
            'replace-with = "local-vendor"\n'
            f'[source.uefi-upstream]\ngit = "{UEFI_URL}"\nreplace-with = "local-vendor"\n'
        )
        (BUILD / "bootloader-offline.toml").write_text(config)
    if args.include_relibc:
        relibc_config = config
        dependencies = {
            "object": ("relibc-object", None, ""),
            "redox-rings": ("relibc-rings", None, ""),
            "redox-buffer-pool": ("relibc-buffer-pool", None, ""),
            "redox_syscall": ("relibc-kernel", "https://github.com/redox-os/kernel.git", "syscall"),
        }
        relibc_lock = tomllib.loads((BUILD / "relibc/Cargo.lock").read_text())
        found = set()
        for package in relibc_lock["package"]:
            if not package.get("source", "").startswith("git+"):
                continue
            name = package["name"]
            if name not in dependencies:
                raise SystemExit(f"Unrecognized relibc git dependency: {name}")
            directory, mirror, subdirectory = dependencies[name]
            source = urlsplit(package["source"][4:])
            upstream = source._replace(query="", fragment="").geturl()
            dependency = checkout(directory, mirror or upstream, source.fragment, args.offline)
            vendor_git_package(dependency / subdirectory)
            relibc_config += f'\n[source.relibc-{name}]\ngit = {json.dumps(upstream)}\n'
            for key, values in parse_qs(source.query).items():
                if key not in ("branch", "tag", "rev") or len(values) != 1:
                    raise SystemExit(f"Unexpected git dependency qualifier: {package['source']}")
                relibc_config += f'{key} = {json.dumps(values[0])}\n'
            relibc_config += 'replace-with = "local-vendor"\n'
            found.add(name)
        if found != set(dependencies):
            raise SystemExit(f"Missing expected relibc git dependencies: {set(dependencies) - found}")
        submodule = subprocess.check_output(
            ["git", "-C", str(BUILD / "relibc"), "ls-tree", "HEAD", "dlmalloc-rs"], text=True)
        revision = submodule.split()[2]
        checkout("relibc/dlmalloc-rs", "https://gitlab.redox-os.org/redox-os/dlmalloc-rs.git",
                 revision, args.offline)
        (BUILD / "relibc-offline.toml").write_text(relibc_config)
    print(f"Vendored {len(packages)} registry packages and pinned fdt into {VENDOR}")


if __name__ == "__main__":
    main()
