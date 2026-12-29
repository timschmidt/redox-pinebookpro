"""Migrate one disposable Redox root in initfs and boot the new copy."""
import copy
import json
from pathlib import Path
import subprocess
import tempfile
import uuid

from board_image import MIB, SECTOR, fat, slot_files, source_parts, table, verify_gpt
from persistent_image import image_tool, sha256
from slot_probe import interrupt_boot
from slot_install import Install, filesystem_info


def check_layout(original, migrated):
    parts = migrated["partitions"]
    if (original["id"] != migrated["id"]
            or [p["name"] for p in parts] != ["EFI", "REDOX_A", "REDOX_B"]):
        raise ValueError("Expected a migrated A/B layout on the original disk")
    esp, a, b = parts
    old_esp, root = original["partitions"]
    for key in ("start", "size", "type", "uuid", "attrs"):
        if esp.get(key) != old_esp.get(key):
            raise ValueError(f"Unexpected change to ESP {key}")
    if (a["uuid"] != root["uuid"] or a["start"] != root["start"]
            or a["type"] != root["type"] or b["type"] != root["type"]
            or len({p["uuid"] for p in parts}) != 3
            or b["start"] != a["start"] + a["size"]
            or b["start"] + b["size"] != (migrated["lastlba"] + 1) // MIB * MIB):
        raise ValueError("Unexpected partition geometry after migration")
    return esp, a, b


class Migration:
    """Only instantiate inside a fresh private temporary directory."""
    label = "migration"

    def __init__(self, image, scratch):
        self.report = json.loads(image.with_name(image.name + ".json").read_text())
        if (self.report["format"] != 1 or "slots" in self.report
                or self.report["image_sha256"] != sha256(image)):
            raise ValueError("Expected a matching single-system board image manifest")
        self.original = table(image.absolute())
        verify_gpt(self.original, uuid.UUID(self.report["disk_uuid"]), self.report["partitions"])
        esp, _ = source_parts(self.original, image.stat().st_size)
        self.image = scratch / "migration.img"
        subprocess.run(["cp", "--reflink=auto", "--sparse=always", "--", image, self.image],
                       check=True)
        self.esp = f"{self.image}@@{esp['start'] * SECTOR}"
        env = scratch / "env"
        env.write_bytes(b"PBP_MIGRATION_TEST=keep\nREDOX_AB_MIGRATE=1\n")
        fat(self.esp, "mmd", "::/redox")
        fat(self.esp, "mcopy", env, "::/redox/env")

    def interrupt(self, args, command, env):
        log = args.output / "interrupted.log"
        interrupt_boot(command, env, log, b"redox-slot: partition table rewritten", args.seconds)
        check_layout(self.original, table(self.image))

    def command(self, slot):
        return b"redox-slot try b --tries 1 && redox-slot status && "

    def verify(self, args):
        log = (args.output / "serial.log").read_bytes()
        if (b"redox-slot: done: slot A is the default, slot B holds a copy" not in log
                or (args.interrupt_copy and b"redox-slot: continuing an earlier migration" not in log)):
            raise ValueError("The initfs migration did not complete")
        migrated = table(self.image)
        esp, a, b = check_layout(self.original, migrated)
        # redox-slot derives the marker from the raw bytes of the ESP GUID.
        disk_id = uuid.UUID(bytes=uuid.UUID(esp["uuid"]).bytes_le)
        expected = slot_files(disk_id, "a", 1)
        expected["env"] = b"PBP_MIGRATION_TEST=keep\n" + expected["env"]
        for name, data in expected.items():
            if fat(self.esp, "mcopy", f"::/redox/{name}", "-") != data:
                raise ValueError(f"Unexpected redox/{name} after migration")
        tool = image_tool()
        for p in [a, b]:
            p.update(filesystem_info(tool, self.image, p))
            p.pop("node", None)
        if (a["redoxfs_uuid"] != self.report["partitions"][1]["redoxfs_uuid"]
                or a["redoxfs_uuid"] == b["redoxfs_uuid"]):
            raise ValueError("Expected the original filesystem plus an independent copy")
        esp.pop("node", None)
        result = dict(format=1, image_sha256=sha256(self.image), partitions=[esp, a, b],
                      slots=dict(default="a", trial_attempts=1, disk_id=disk_id.hex))
        self.image.with_name(self.image.name + ".json").write_text(json.dumps(result))
        return result


def change_and_boot(args, boot):
    """Give the guest write access to a new private copy and verify it on the next boot."""
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.output) as tmp:
        if args.install_test:
            change = Install(args.image, Path(tmp), args.install_test, stage_first=args.stage_first)
        else:
            change = Migration(args.image, Path(tmp))
        first = copy.copy(args)
        first.output = args.output / change.label
        if boot(first, change=change):
            return 1
        result = change.verify(first)
        trial = copy.copy(args)
        trial.image = change.image
        trial.output = args.output / "trial"
        trial.slot_test = True
        trial.migration_test = trial.interrupt_copy = False
        trial.install_test = None
        if boot(trial):
            return 1
        if sha256(args.image) != change.report["image_sha256"]:
            raise ValueError("The original board image changed")
        result.update(source_sha256=change.report["image_sha256"], status="passed",
                      resumed=args.interrupt_copy, trial_confirmed=True)
        (args.output / f"{change.label}.json").write_text(json.dumps(result, indent=2) + "\n")
        print(f"Verified GPT, ESP, cloned RedoxFS and trial boot after {change.label}")
    return 0
