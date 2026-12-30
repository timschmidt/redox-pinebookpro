#!/usr/bin/env python3
"""Record the three boot-tested images and their installer-selected package inputs."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]
TARGET = "aarch64-unknown-redox"
PROFILES = ("minimal", "desktop", "full")


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def selected_packages(log, profile):
    target = f"build/aarch64/{profile}/harddrive.img"
    # Recipe output can look exactly like package additions (SQLite
    # configure prints "  + json"). Only read the final installer run,
    # including both its bootloader and root filesystem transactions.
    _, invocation, install = log.rpartition(f"--config-name={profile} ")
    install, published, _ = install.partition(f"mv {target}.partial {target}")
    install, committed, _ = install.rpartition("Commit done.")
    if not (invocation and published and committed):
        raise ValueError(f"{profile}: expected a complete Make image build log")
    packages = set(re.findall(r"^  \+ ([a-zA-Z0-9_.+-]+)$", install, re.MULTILINE))
    if not {"base", "kernel", "bootloader", "relibc"} <= packages:
        raise ValueError(f"{profile}: missing installer package list")
    return packages


def compare_inventory(profile, selected, installed):
    if sorted(selected) != installed:
        missing = sorted(selected.difference(installed))
        extra = sorted(set(installed).difference(selected))
        raise ValueError(f"{profile}: pkg list differs from installer "
                         f"(missing {missing}, unexpected {extra})")


def image_info(redox, evidence, profile):
    image = redox / "build/aarch64" / profile / "harddrive.img"
    report = json.loads((evidence / profile / "result.json").read_text())
    if (report["status"] != "passed" or not report["serial_login_and_sleep_verified"]
            or report["online_cpus"] != 6 or report["disk"] != "nvme"
            or report["limitations"] or report["image_sha256"] != sha256(image)):
        raise ValueError(f"{profile}: expected a matching six-CPU NVMe smoke test")
    log = (evidence / f"{profile}.log").read_text(errors="replace")
    packages = selected_packages(log, profile)
    image_info = dict(bytes=image.stat().st_size, sha256=report["image_sha256"],
                      packages=len(packages), boot_utc=report["time_utc"])
    if report.get("installed_packages") is not None:
        compare_inventory(profile, packages, report["installed_packages"])
        image_info["guest_inventory_verified"] = True
    return image_info, packages


def capture(redox, profile, image, packages):
    # Cookbook shares a repository between profiles. A later build can
    # publish another variant under the same name (e.g. source vs binary).
    repo = redox / "repo" / TARGET
    prefix = redox / "prefix" / TARGET
    variants = {}
    for name in sorted(packages):
        meta = tomllib.loads((repo / f"{name}.toml").read_text())
        if meta["name"] != name or meta["target"] != TARGET:
            raise ValueError(f"Unexpected package metadata for {name}")
        digest = meta.get("blake3")
        if digest and (repo / f"{name}.pkgar").stat().st_size != meta["storage_size"]:
            raise ValueError(f"Unexpected package size for {name}")
        variants[name] = [meta.get("source_identifier", "-"), digest or "-"]

    tools = {name: sha256(prefix / name) for name in
             ("clang-install.tar.gz", "gcc-install.tar.gz", "rust-install.tar.gz")}
    hashes = json.loads(subprocess.check_output(
        [ROOT / "scripts/check-image.py", "--redox", redox, "--profile", profile]))
    return dict(image=image, packages=variants, toolchain_sha256=tools, installed_sha256=hashes)


def package_table(captures):
    selected = {}
    for profile, inputs in captures.items():
        for name, (source, digest) in inputs["packages"].items():
            selected.setdefault((name, source, digest), []).append(profile)
    rows = ["package\tprofiles\tsource_identifier\tpackage_blake3"]
    for (name, source, digest), profiles in sorted(selected.items()):
        rows.append("\t".join([name, ",".join(profiles), source, digest]))
    return "\n".join(rows) + "\n"


def record(redox, evidence, only=None):
    captures = {}
    for profile in [only] if only else PROFILES:
        image, packages = image_info(redox, evidence, profile)
        path = evidence / profile / "inputs.json"
        if only or not path.exists():
            inputs = capture(redox, profile, image, packages)
            path.write_text(json.dumps(inputs, indent=2) + "\n")
        else:
            inputs = json.loads(path.read_text())
            if inputs["image"] != image or set(inputs["packages"]) != packages:
                raise ValueError(f"{profile}: saved inputs differ from this boot or install log")
        captures[profile] = inputs

    if only:
        return
    tools = captures["minimal"]["toolchain_sha256"]
    if any(c["toolchain_sha256"] != tools for c in captures.values()):
        raise ValueError("Toolchain changed between builds")
    images = {p: dict(c["image"], installed_sha256=c["installed_sha256"])
              for p, c in captures.items()}
    (evidence / "packages.tsv").write_text(package_table(captures))
    (evidence / "images.json").write_text(json.dumps(
        dict(images=images, toolchain_sha256=tools), indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path, help="directory with PROFILE.log and PROFILE/result.json")
    parser.add_argument("--redox", type=Path, default=ROOT / "redox")
    parser.add_argument("--capture", choices=PROFILES,
                        help="snapshot one tested profile before building another")
    args = parser.parse_args()
    record(args.redox.resolve(), args.evidence, args.capture)
