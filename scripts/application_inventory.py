"""Hash application trees identically in a mounted full image and on Redox."""
import hashlib
import json
from pathlib import Path
import stat
import sys

TREES = ("usr/bin", "usr/games", "usr/libexec", "usr/lib/servo/bin",
         "usr/share/ui/apps", "usr/share/applications")


def entries(directory):
    # Do not follow /usr/bin links into the host's root when inspecting
    # a mounted image. Compare link targets as strings on both systems.
    for path in sorted(directory.iterdir()):
        mode = path.lstat().st_mode
        if stat.S_ISDIR(mode):
            yield from entries(path)
        elif stat.S_ISLNK(mode):
            yield path, ["link", str(path.readlink())]
        elif stat.S_ISREG(mode):
            with path.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            yield path, ["file", bool(mode & 0o111), digest]
        else:
            raise ValueError(f"Unexpected special file: {path}")


def inventory(root):
    result = {}
    for name in TREES:
        directory = root / name
        digest = hashlib.sha256()
        count = 0
        for path, fields in entries(directory):
            row = [str(path.relative_to(directory)), *fields]
            digest.update((json.dumps(row, separators=(",", ":")) + "\n").encode())
            count += 1
        if not count:
            raise ValueError(f"Empty application directory: {directory}")
        result[name] = {"entries": count, "sha256": digest.hexdigest()}
    return result


if __name__ == "__main__":
    print(json.dumps(inventory(Path(sys.argv[1] if len(sys.argv) > 1 else "/")),
                     sort_keys=True, indent=2))
