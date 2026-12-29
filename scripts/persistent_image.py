"""Shared read-only checks for persistent Redox disk images."""
import hashlib
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def partitions(table, length):
    """Validate the two partitions we use before invoking either reader."""
    if table["label"] != "gpt" or table["unit"] != "sectors":
        raise ValueError("Expected a GPT with sector offsets")
    sector = table["sectorsize"]
    if sector not in (512, 4096):
        raise ValueError("Unexpected sector size")
    offsets = {}
    end = 0
    for part in sorted(table["partitions"], key=lambda p: p["start"]):
        start = sector * part["start"]
        size = sector * part["size"]
        if start <= 0 or size <= 0 or start < end or start + size > length:
            raise ValueError("Overlapping or out-of-range partitions")
        end = start + size
        name = part.get("name")
        if name in ("EFI", "REDOX"):
            if name in offsets:
                raise ValueError(f"Duplicate {name} partition")
            offsets[name] = start
    if offsets.keys() != {"EFI", "REDOX"}:
        raise ValueError("Expected EFI and REDOX partitions")
    return offsets


def image_tool():
    target = ROOT / ".build/host-tools-target"
    subprocess.run(["cargo", "build", "--locked", "--release", "--quiet", "--target-dir", target,
                    "--manifest-path", ROOT / "tools/redoxfs-image/Cargo.toml"], check=True)
    return target / "release/redoxfs-image"


def redoxfs(tool, image, offset, op, guest, local):
    subprocess.run([tool, image, str(offset), op, guest, local], check=True,
                   stdout=subprocess.DEVNULL)
