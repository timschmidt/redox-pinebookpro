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
    if (f"--config-name={profile} " not in log or
            f"mv {target}.partial {target}" not in log or "Commit done." not in log):
        raise ValueError(f"{profile}: expected a complete Make image build log")
    packages = set(re.findall(r"^  \+ ([a-zA-Z0-9_.+-]+)$", log, re.MULTILINE))
    if not {"base", "kernel", "bootloader", "relibc"} <= packages:
        raise ValueError(f"{profile}: missing installer package list")
    return packages


def record(redox, evidence):
    repo = redox / "repo" / TARGET
    prefix = redox / "prefix" / TARGET
    selected = {}
    images = {}
    for profile in PROFILES:
        image = redox / "build/aarch64" / profile / "harddrive.img"
        report = json.loads((evidence / profile / "result.json").read_text())
        if (report["status"] != "passed" or not report["serial_login_and_sleep_verified"]
                or report["online_cpus"] != 6 or report["disk"] != "nvme"
                or report["limitations"] or report["image_sha256"] != sha256(image)):
            raise ValueError(f"{profile}: expected a matching six-CPU NVMe smoke test")
        log = (evidence / f"{profile}.log").read_text(errors="replace")
        packages = selected_packages(log, profile)
        for pkg in packages:
            selected.setdefault(pkg, []).append(profile)
        images[profile] = dict(bytes=image.stat().st_size, sha256=report["image_sha256"],
                               packages=len(packages), boot_utc=report["time_utc"])

    rows = ["package\tprofiles\tsource_identifier\tpackage_blake3"]
    for name, profiles in sorted(selected.items()):
        meta = tomllib.loads((repo / f"{name}.toml").read_text())
        if meta["name"] != name or meta["target"] != TARGET:
            raise ValueError(f"Unexpected package metadata for {name}")
        digest = meta.get("blake3")
        if digest and (repo / f"{name}.pkgar").stat().st_size != meta["storage_size"]:
            raise ValueError(f"Unexpected package size for {name}")
        rows.append("\t".join([name, ",".join(profiles), meta.get("source_identifier", "-"),
                               digest or "-"]))

    tools = {name: sha256(prefix / name) for name in
             ("clang-install.tar.gz", "gcc-install.tar.gz", "rust-install.tar.gz")}
    subprocess.run([ROOT / "scripts/check-initfs.sh"], cwd=redox, check=True)
    (evidence / "packages.tsv").write_text("\n".join(rows) + "\n")
    (evidence / "images.json").write_text(json.dumps(
        dict(images=images, toolchain_sha256=tools), indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path, help="directory with PROFILE.log and PROFILE/result.json")
    parser.add_argument("--redox", type=Path, default=ROOT / "redox")
    args = parser.parse_args()
    record(args.redox.resolve(), args.evidence)
