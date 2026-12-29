"""Cross-check a board image manifest, UEFI selection and Redox's disk choice."""
import json
import os
import selectors
import subprocess
import time
import uuid

from board_image import SECTOR, fat, slot_files
from persistent_image import sha256


def metadata(image):
    manifest = image.with_name(image.name + ".json")
    if not manifest.is_file() or not image.is_file():
        raise ValueError(f"Missing board image or adjacent manifest for {image}")
    report = json.loads(manifest.read_text())
    if report.get("format") != 1 or "slots" not in report or report["image_sha256"] != sha256(image):
        raise ValueError(f"Expected a matching A/B board image manifest for {image}")
    return report


def roots(report):
    parts = report["partitions"]
    if [p["name"] for p in parts] != ["EFI", "REDOX_A", "REDOX_B"]:
        raise ValueError("Expected EFI, REDOX_A and REDOX_B in order")
    ids = {p["name"][-1]: str(uuid.UUID(p["redoxfs_uuid"])) for p in parts[1:]}
    if ids["A"] == ids["B"]:
        raise ValueError("A and B must be independent roots")
    return ids


def nvme(slot):
    return f"/scheme/disk.pci-0000-00-{slot:02x}.0-nvme/1"


def other(slot):
    return {"A": "B", "B": "A"}[slot]


def status(text, path, default, filesystems, running=None, confirmed=False, remaining=0,
           failed=None, pending=False):
    expected = [f"disk: {path}", f"default: slot {default}"]
    if running:
        suffix = " (trial boot, confirmed)" if confirmed else ""
        if pending:
            suffix = " (trial boot, not confirmed yet)"
        expected.append(f"running: slot {running}{suffix}")
    else:
        expected.append("running: not booted from a slot on this disk")
    if remaining or pending:
        expected.append(f"next boot: trial of slot {other(default)} ({remaining} boots left)")
    if failed:
        expected.append(f"last trial that did not confirm: slot {failed}")
    rows = [line for line in text.splitlines() if line.startswith(
        ("disk: ", "default: ", "running: ", "next boot: ", "last trial "))]
    if sorted(rows) != sorted(expected):
        raise ValueError(f"Expected {expected}, received {rows}")
    for index, slot in enumerate("AB", 2):
        detail = "in use" if running == slot else f"RedoxFS {filesystems[slot]} "
        if f"slot {slot} (partition {index}): {detail}" not in text:
            raise ValueError(f"Unexpected status for slot {slot} on {path}")


def interrupt_boot(command, env, log, expect, timeout):
    """Stop a disposable guest as soon as its serial checkpoint arrives."""
    data = bytearray()
    entered = False
    deadline = time.monotonic() + timeout
    with log.open("wb") as serial, selectors.DefaultSelector() as selector, \
            subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, env=env) as process:
        selector.register(process.stdout, selectors.EVENT_READ)
        try:
            while time.monotonic() < deadline:
                if not selector.select(0.2):
                    continue
                chunk = os.read(process.stdout.fileno(), 65536)
                if not chunk:
                    break
                serial.write(chunk)
                data.extend(chunk)
                if not entered and b"Press e to edit boot environment" in data:
                    process.stdin.write(b"\r")
                    process.stdin.flush()
                    entered = True
                if expect in data:
                    return
        finally:
            process.terminate()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
    raise ValueError(f"Expected boot checkpoint not reached, see {log}")


class SlotProbe:
    def __init__(self, report, slot, switch=False, peer=None, peer_slot=None, rollback=False,
                 readonly=False, manual=False):
        if rollback and (switch or not 1 <= report["slots"]["trial_attempts"] <= 3):
            raise ValueError("Rollback test needs 1 to 3 trial boots and no menu switch")
        self.rollback = rollback
        self.readonly = readonly
        self.esp = report["partitions"][0]["start"] * SECTOR
        self.filesystems = roots(report)
        self.path, self.switch, self.peer = nvme(slot), switch, peer
        self.peer_path = nvme(peer_slot) if peer else None
        self.default = report["slots"]["default"].upper()
        self.tries = report["slots"]["trial_attempts"]
        if readonly and (switch or rollback or not self.tries):
            raise ValueError("Read-only test needs an automatic trial")
        self.trial = bool(self.tries and not switch and not rollback and not readonly)
        if manual and not self.trial:
            raise ValueError("Manual confirmation needs an active trial boot")
        self.manual = manual
        self.running = other(self.default) if self.trial or (switch and not self.tries) else self.default
        self.disk_id = report["slots"]["disk_id"]
        self.root = self.filesystems[self.running]
        if peer and (self.disk_id == peer["slots"]["disk_id"]
                     or set(roots(report).values()) & set(roots(peer).values())):
            raise ValueError("Use independent images for the second disk")

    def prepare_copy(self, args, command, env, scratch):
        """Only the new temporary file is ever opened writable by QEMU."""
        image = scratch / "attempts.img"
        subprocess.run(["cp", "--reflink=auto", "--sparse=always", "--", args.image, image],
                       check=True)
        boot = command.copy()
        drive = boot.index("-drive") + 1
        boot[drive] = f"if=none,id=redox,file={str(image).replace(',', ',,')},format=raw"
        if self.readonly:
            # EDK II rejects a write open on this file. RedoxFS remains
            # writable so the default system can boot all the way to init.
            fat(f"{image}@@{self.esp}", "mattrib", "+r", "::/redox/slot")
            boot[drive] += ",snapshot=on"
            return boot
        trial = other(self.default)
        fs = self.filesystems[trial]
        for i in range(self.tries):
            log = args.output / f"interrupted-{i + 1}.log"
            interrupt_boot(boot, env, log, f"RedoxFS {fs}:".encode(), args.seconds)
            remaining = self.tries - i - 1
            # A pending trial at zero still needs try= and tries=0.
            expected = slot_files(uuid.UUID(self.disk_id), self.default.lower(), 1)["slot"]
            expected = expected.replace(b"tries=1", f"tries={remaining}".encode())
            record = fat(f"{image}@@{self.esp}", "mcopy", "::/redox/slot", "-")
            if record != expected:
                raise ValueError(f"Expected {remaining} trials left after attempt {i + 1}")
        # Boot the exhausted state once more and inspect the actual fallback.
        boot[drive] += ",snapshot=on"
        return boot

    def command(self):
        cmd = ("printf '%s_%s\\n' PBP SLOTS && redox-slot status && "
               "printf '%s_%s\\n' PBP SLOTS_END && ")
        if self.manual:
            cmd = ("printf '%s_%s\\n' PBP PENDING && redox-slot status && "
                   "printf '%s_%s\\n' PBP CHECKED && redox-slot mark-good && " + cmd)
        if self.peer:
            # Deliberate failure on the snapshot of the other disk. Check
            # both the error reason and the unchanged peer's slot record.
            cmd += (f"redox-slot --disk {self.peer_path} mark-good || "
                    "printf '%s_%s\\n' PBP REFUSED && "
                    f"redox-slot --disk {self.peer_path} status && "
                    "printf '%s_%s\\n' PBP PEER_END && ")
        return cmd.encode()

    def verify(self, serial):
        text = serial.decode(errors="replace")
        selected = f"System slot {self.running}"
        if self.trial:
            selected += f" (trial boot, {self.tries - 1} more after this)"
        elif self.rollback:
            selected += " (trial of the other slot ran out of tries)"
        elif self.readonly and r"Warning: could not update redox\slot, using default" not in text:
            raise ValueError("Missing EFI slot state write failure")
        elif self.switch:
            selected += " (chosen in the boot menu)"
        if (selected not in text.splitlines() or f"RedoxFS {self.root}:" not in text
                or f"REDOX_SLOT_DISK={self.disk_id}" not in text):
            raise ValueError("Loader did not select the expected slot, filesystem and ESP")
        if text.count("\nPBP_SLOTS\n") != 1 or text.count("\nPBP_SLOTS_END\n") != 1:
            raise ValueError("Missing slot report")
        if self.manual:
            before = text.partition("\nPBP_SLOTS\n")[0]
            _, start, report = before.partition("\nPBP_PENDING\n")
            report, end, result = report.partition("\nPBP_CHECKED\n")
            if not start or not end or f"redox-slot: slot {self.running} confirmed" not in result:
                raise ValueError("Missing manual confirmation")
            status(report, self.path, self.default, self.filesystems, self.running,
                   remaining=self.tries - 1, pending=True)
        local, _, peer = text.split("\nPBP_SLOTS\n")[1].partition("\nPBP_SLOTS_END\n")
        status(local, self.path, self.running if self.trial else self.default, self.filesystems,
               self.running, self.trial, self.tries if self.switch or self.readonly else 0,
               other(self.default) if self.rollback else None)
        if self.peer:
            refusal = f"redox-slot: {self.peer_path}: not the boot disk\n"
            if (refusal not in peer or "\nPBP_REFUSED\n" not in peer
                    or "\nPBP_PEER_END\n" not in peer):
                raise ValueError("Missing refusal to confirm the other disk")
            slots = self.peer["slots"]
            status(peer.split("\nPBP_PEER_END\n")[0], self.peer_path, slots["default"].upper(),
                   roots(self.peer), remaining=slots["trial_attempts"])
        return dict(disk=self.path, running=self.running, filesystem=self.root,
                    trial_confirmed=self.trial, manual_confirmation=self.manual, menu_switch=self.switch,
                    peer_refused=self.peer_path, interrupted_attempts=self.tries if self.rollback else 0,
                    readonly_fallback=self.readonly)
