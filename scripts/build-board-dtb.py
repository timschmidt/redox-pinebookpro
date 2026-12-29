#!/usr/bin/env python3
"""Build the upstream Pinebook Pro DTB from a pinned Linux revision."""
import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import posixpath
import re
import subprocess

ROOT = Path(__file__).resolve().parent.parent


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--displayport", action="store_true",
                        help="build a separate test DTB enabling the Cadence DP node")
    parser.add_argument("--list-missing", action="store_true", help="list missing source paths without downloading")
    args = parser.parse_args()
    origin = json.loads((ROOT / "linux-board-dtb.json").read_text())
    cache = ROOT / ".build/linux-board-dts"
    pending = [origin["source"]]
    seen = set()
    missing = []
    while pending:
        name = pending.pop()
        if name in seen:
            continue
        seen.add(name)
        if len(seen) > 100 or not re.fullmatch(r"[a-zA-Z0-9_./-]+", name) or ".." in PurePosixPath(name).parts:
            raise SystemExit("Unexpected include path or dependency count")
        path = cache / name
        if not path.exists() and not path.is_symlink():
            if args.offline or args.list_missing:
                missing.append(name)
                continue
            path.parent.mkdir(parents=True, exist_ok=True)
            url = f"https://raw.githubusercontent.com/torvalds/linux/{origin['revision']}/{name}"
            subprocess.run(["curl", "--fail", "--location", "--retry", "3", url, "--output", str(path)], check=True)
        # raw.githubusercontent.com returns a git symlink's target text,
        # not the target file (notably linux-event-codes.h).
        target = str(path.readlink()) if path.is_symlink() else path.read_text().strip()
        if re.fullmatch(r"(?:\.\./)+[a-zA-Z0-9_./-]+\.h", target):
            dependency = posixpath.normpath(str(PurePosixPath(name).parent / target))
            if not dependency.startswith("include/") or ".." in PurePosixPath(dependency).parts:
                raise SystemExit("Symlink escapes Linux include directory")
            if not path.is_symlink():
                path.unlink()
                path.symlink_to(target)
            pending.append(dependency)
            continue
        for delimiter, include in re.findall(r'^\s*#include\s*([<"])([^>"]+)[>"]', path.read_text(), re.MULTILINE):
            if delimiter == "<":
                dependency = "include/" + include
            else:
                dependency = str(PurePosixPath(name).parent / include)
            pending.append(posixpath.normpath(dependency))
    if args.list_missing:
        print(json.dumps(sorted(missing)))
        return
    if missing:
        raise SystemExit("Missing sources: " + ", ".join(sorted(missing)))
    output = ROOT / ".build/board"
    if args.displayport:
        output = output / "displayport"
    output.mkdir(parents=True, exist_ok=True)
    preprocessed = output / "rk3399-pinebook-pro.pp.dts"
    dtb = output / "rk3399-pinebook-pro.dtb"
    subprocess.run(["cpp", "-nostdinc", "-undef", "-D__DTS__", "-x", "assembler-with-cpp",
                    "-I", str(cache / "include"), "-I", str(cache / PurePosixPath(origin["source"]).parent),
                    str(cache / origin["source"]), "-o", str(preprocessed)], check=True)
    if args.displayport:
        overlay = '\n&cdn_dp { status = "okay"; };\n'
        with preprocessed.open("a") as dts:
            dts.write(overlay)
    subprocess.run(["dtc", "-q", "-I", "dts", "-O", "dtb", "-o", str(dtb), str(preprocessed)], check=True)
    provenance = {"upstream": origin, "dtb_sha256": hashlib.sha256(dtb.read_bytes()).hexdigest(),
                  "sources": {name: hashlib.sha256(str((cache / name).readlink()).encode() if (cache / name).is_symlink()
                                                   else (cache / name).read_bytes()).hexdigest() for name in sorted(seen)}}
    if args.displayport:
        provenance["dts_append"] = overlay
    (output / "provenance.json").write_text(json.dumps(provenance, indent=2) + "\n")
    print(f"Built {dtb} from {len(seen)} pinned Linux source files")


if __name__ == "__main__":
    main()
