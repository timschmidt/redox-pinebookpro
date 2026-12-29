"""Read back the inactive root produced by redox-slot install on disposable media."""
import json
import subprocess
import uuid

from board_image import SECTOR, fat, slot_files, source_parts, table, verify_gpt
from persistent_image import image_tool, redoxfs, sha256
from slot_probe import metadata, nvme, other, roots


def filesystem_info(tool, disk, part):
    info = subprocess.check_output([tool, disk, str(part["start"] * SECTOR),
                                    "info", str(part["size"] * SECTOR)], text=True)
    values = dict(line.split("=", 1) for line in info.splitlines())
    return dict(redoxfs_uuid=uuid.UUID(values["uuid"]).hex, redoxfs_bytes=int(values["size"]))


def source_partition(image, part):
    # sfdisk numbers the first partition 1, the Redox disk scheme calls it p0.
    name = part["node"]
    prefix = str(image)
    if prefix[-1].isdigit():
        prefix += "p"
    number = name[len(prefix):]
    if (not name.startswith(prefix) or not number.isascii() or not number.isdecimal()
            or number.startswith("0") or not 1 <= int(number) <= 128):
        raise ValueError("Unexpected source partition number")
    return int(number) - 1


def distinct_roots(report, source):
    ids = set(roots(report).values())
    ids.add(str(uuid.UUID(source["redoxfs_uuid"])))
    if len(ids) != 3:
        raise ValueError("Use an update image with a separate root UUID")
    return ids


class Install:
    label = "install"
    marker = "/home/user/slot-install-test"

    def __init__(self, image, scratch, update, *, stage_first=False):
        self.stage_first = stage_first
        self.report = metadata(image)
        slots = self.report["slots"]
        if slots["trial_attempts"]:
            raise ValueError("Use an A/B disk without pending trials for --install-test")
        self.default = slots["default"].upper()
        self.target = other(self.default)
        self.source = update.absolute()
        if not self.source.is_file():
            raise ValueError("Expected a regular persistent update image")
        self.update_sha = sha256(self.source)
        _, root = source_parts(table(self.source), self.source.stat().st_size)
        self.number = source_partition(self.source, root)
        self.tool = image_tool()
        self.root = root
        self.ids = distinct_roots(self.report, filesystem_info(self.tool, self.source, root))
        self.image = scratch / "slots.img"
        subprocess.run(["cp", "--reflink=auto", "--sparse=always", "--", image, self.image],
                       check=True)

    def command(self, slot):
        device = f"{nvme(slot)}p{self.number}"
        install = f"redox-slot install {device} --tries 1 && "
        schedule = ""
        if self.stage_first:
            install = f"redox-slot stage {device} && redox-slot status && "
            schedule = f"redox-slot try {self.target} --tries 1 && "
        # Exercise the offline writer before replacing that filesystem.
        # The second compare reads the kept file from the fresh install.
        return (f"printf keepme > {self.marker} && "
                f"redox-slot put {self.target} {self.marker} /slot-put-test && "
                f"redox-slot compare {self.target} {self.marker} /slot-put-test && "
                f"{install}"
                f"redox-slot compare {self.target} {self.marker} {self.marker} && "
                f"{schedule}redox-slot status && ").encode()

    def verify(self, args):
        log = (args.output / "serial.log").read_bytes().replace(b"\r", b"")
        if (log.count(f"verified /slot-put-test in slot {self.target}".encode()) != 2
                or f"verified {self.marker} in slot {self.target}".encode() not in log):
            raise ValueError("Missing slot file readback before or after install")
        if self.stage_first:
            message = f"redox-slot: slot {self.target} staged, boot selection unchanged".encode()
            before = log.partition(message)[2].partition(f"verified {self.marker}".encode())[0]
            if f"default: slot {self.default}\n".encode() not in before or b"next boot: trial" in before:
                raise ValueError("Staging changed boot selection before the explicit try")
        else:
            message = f"redox-slot: slot {self.target} installed".encode()
        if (message not in log
                or f"default: slot {self.default}\n".encode() not in log
                or f"next boot: trial of slot {self.target} (1 boots left)".encode() not in log):
            raise ValueError("Install did not leave the original root as the fallback")
        if sha256(self.source) != self.update_sha:
            raise ValueError("The update source image changed")
        gpt = table(self.image)
        parts = self.report["partitions"]
        verify_gpt(gpt, uuid.UUID(self.report["disk_uuid"]), parts)
        esp = f"{self.image}@@{parts[0]['start'] * SECTOR}"
        disk_id = self.report["slots"]["disk_id"]
        for name, data in slot_files(uuid.UUID(disk_id), self.default.lower(), 1).items():
            if fat(esp, "mcopy", f"::/redox/{name}", "-") != data:
                raise ValueError(f"Unexpected redox/{name} after install")
        target = parts[1 if self.target == "A" else 2]
        current = parts[1 if self.default == "A" else 2]
        if filesystem_info(self.tool, self.image, current)["redoxfs_uuid"] != current["redoxfs_uuid"]:
            raise ValueError("The active filesystem changed identity")
        target.update(filesystem_info(self.tool, self.image, target))
        identifier = str(uuid.UUID(target["redoxfs_uuid"]))
        if identifier in self.ids or f"verified slot {self.target} {identifier}".encode() not in log:
            raise ValueError("Missing readback of a new filesystem identity")
        copied = self.image.parent / "copy"
        expected = self.image.parent / "expected"
        offset = target["start"] * SECTOR
        redoxfs(self.tool, self.image, offset, "get", self.marker, copied)
        if copied.read_bytes() != b"keepme":
            raise ValueError("User marker was not kept")
        for name in ["/usr/lib/boot/kernel", "/usr/lib/boot/initfs", "/usr/bin/redox-slot"]:
            redoxfs(self.tool, self.source, self.root["start"] * SECTOR, "get", name, expected)
            redoxfs(self.tool, self.image, offset, "get", name, copied)
            if sha256(copied) != sha256(expected):
                raise ValueError(f"Installed {name} differs from the update")
        result = dict(format=1, image_sha256=sha256(self.image), partitions=parts,
                      update_sha256=self.update_sha, stage_first=self.stage_first,
                      slots=dict(default=self.default.lower(), trial_attempts=1, disk_id=disk_id))
        self.image.with_name(self.image.name + ".json").write_text(json.dumps(result))
        return result
