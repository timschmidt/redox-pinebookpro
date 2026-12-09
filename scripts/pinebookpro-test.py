#!/usr/bin/env python3
"""Automate the confirmed Pinebook Pro's SD/U-Boot/UEFI/serial test cycle.

Start with the laptop powered off. With --flash, put the confirmed spare card
in the host reader first; move it to the laptop when instructed. All firmware
environment changes are temporary. Results and complete raw UART data are
written under .build/auto-hardware/. No interactive command typing is needed.
"""
import argparse
from datetime import datetime, timezone
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import pwd
import re
import select
import signal
import stat
import subprocess
import sys
import termios
import time

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location("serial_capture", ROOT / "scripts/capture-serial.py")
SERIAL = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SERIAL)
PROMPT = re.compile(rb"(?:^|[\r\n])=> ")
COMMAND_ERROR = re.compile(rb"Unknown command|FDT_ERR|\*\*.*(?:[Ee]rror|[Uu]nable)|Bad device|[Ff]ailed|[Ss]yntax error|not supported")


def notice(text):
    try:
        os.write(1, (text + "\n").encode())
    except (BlockingIOError, BrokenPipeError):
        pass


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_verify(image, device):
    """Write and independently read back the image using an already-open fd."""
    expected = digest(image)
    os.lseek(device, 0, os.SEEK_SET)
    with image.open("rb") as source:
        while data := source.read(4 * 1024 * 1024):
            remaining = memoryview(data)
            while remaining:
                count = os.write(device, remaining)
                if count <= 0:
                    raise OSError("card write made no progress")
                remaining = remaining[count:]
    os.fsync(device)
    os.lseek(device, 0, os.SEEK_SET)
    readback = hashlib.sha256()
    remaining = image.stat().st_size
    while remaining:
        data = os.read(device, min(remaining, 4 * 1024 * 1024))
        if not data:
            raise OSError("card readback ended early")
        readback.update(data)
        remaining -= len(data)
    if readback.hexdigest() != expected:
        raise OSError("card readback SHA-256 differs from the input image")
    return expected


def flash_spare(image, path):
    path = path.resolve()
    info = path.stat()
    sysfs = Path("/sys/class/block") / path.name
    # This session's explicitly confirmed spare: removable 7.5 GiB card,
    # SDDR-B531 reader. Refuse a changed device identity or a partition path.
    if (not stat.S_ISBLK(info.st_mode) or (sysfs / "partition").exists()
            or (sysfs / "removable").read_text().strip() != "1"
            or (sysfs / "size").read_text().strip() != "15728640"
            or (sysfs / "device/model").read_text().strip() != "SDDR-B531"):
        raise RuntimeError(f"{path} does not match the confirmed spare SD card/reader")
    if image.stat().st_size != 536870912:
        raise RuntimeError("expected the prepared 512 MiB bring-up image")
    nodes = [path] + [Path("/dev") / node.name for node in sysfs.glob(path.name + "*")
                     if (node / "partition").exists()]
    mounts = {line.split()[2] for line in Path("/proc/self/mountinfo").read_text().splitlines()}
    for node in nodes:
        dev = node.stat().st_rdev
        if f"{os.major(dev)}:{os.minor(dev)}" in mounts:
            subprocess.run(["umount", str(node)], check=True)
    fd = os.open(path, os.O_RDWR | os.O_EXCL)
    try:
        if os.fstat(fd).st_rdev != info.st_rdev:
            raise RuntimeError("card device identity changed during open")
        return write_verify(image, fd)
    finally:
        os.close(fd)


def drop_sudo_privileges():
    if os.geteuid() == 0 and os.environ.get("SUDO_UID"):
        uid = int(os.environ["SUDO_UID"])
        gid = int(os.environ["SUDO_GID"])
        if uid:
            os.setgroups(os.getgrouplist(pwd.getpwuid(uid).pw_name, gid))
            os.setgid(gid)
            os.setuid(uid)


def stop_previous_captures(device):
    """Stop only picocom/our raw capture holding this exact device."""
    target = str(Path(device).resolve())
    stopped = []
    for process in Path("/proc").iterdir():
        if not process.name.isdigit() or int(process.name) == os.getpid():
            continue
        try:
            command = (process / "cmdline").read_bytes().split(b"\0")
            names = [Path(os.fsdecode(arg)).name for arg in command if arg]
            if not names or (names[0] != "picocom" and "capture-serial.py" not in names):
                continue
            if not any(os.path.realpath(fd) == target for fd in (process / "fd").iterdir()):
                continue
            os.kill(int(process.name), signal.SIGTERM)
            stopped.append(int(process.name))
        except (OSError, ProcessLookupError):
            continue
    if stopped:
        notice(f"Stopped previous capture(s): {stopped}")
        time.sleep(0.2)
    return stopped


def watch(args):
    """Rearm after each trial and wait through USB adapter disconnections."""
    output = args.output or ROOT / ".build/auto-hardware"
    output.mkdir(parents=True, exist_ok=True)
    notice("Watching for boot cycles. Ctrl-C stops; USB reconnects are handled automatically.")
    try:
        while True:
            if not Path(args.serial).exists():
                notice(f"Waiting for serial adapter: {args.serial}")
                while not Path(args.serial).exists():
                    time.sleep(0.5)
            destination = output / datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ")
            command = [sys.executable, str(Path(__file__).resolve()),
                       "--serial", args.serial, "--image", str(args.image),
                       "--baud", str(args.baud), "--boot-timeout", str(args.boot_timeout),
                       "--serial-idle-timeout", str(args.serial_idle_timeout),
                       "--output", str(destination)]
            if args.takeover:
                command.append("--takeover")
            child = subprocess.Popen(command)
            try:
                child.wait()
            finally:
                if child.poll() is None:
                    child.send_signal(signal.SIGINT)
                    child.wait(timeout=5)
            notice("Rearming for the next power cycle.")
            time.sleep(0.5)
    except KeyboardInterrupt:
        return 0


class Session:
    def __init__(self, fd, output, report, idle_timeout=30):
        self.fd, self.output, self.report = fd, output, report
        self.log = (output / "serial.log").open("ab", buffering=0)
        self.pending = bytearray()
        self.query_tail = b""
        self.last_status = 0
        self.last_rx = time.monotonic()
        self.idle_timeout = idle_timeout

    def status(self, stage):
        self.report["stage"] = stage
        self.report["serial_bytes"] = self.log.tell()
        self.report["serial_quiet_seconds"] = round(time.monotonic() - self.last_rx, 1)
        temporary = self.output / "status.json.partial"
        temporary.write_text(json.dumps(self.report, indent=2) + "\n")
        temporary.replace(self.output / "status.json")
        try:
            os.write(1, f"[{stage}] {self.report['serial_bytes']} serial bytes; log: {self.output / 'serial.log'}\n".encode())
        except (BlockingIOError, BrokenPipeError):
            pass
        self.last_status = time.monotonic()

    def send(self, value):
        deadline = time.monotonic() + 5
        data = memoryview(value)
        while data:
            if time.monotonic() >= deadline:
                raise TimeoutError("host serial transmit stalled")
            if not select.select([], [self.fd], [], 0.1)[1]:
                continue
            try:
                count = os.write(self.fd, data)
                data = data[count:]
            except BlockingIOError:
                pass

    def pump(self, seconds=0.1):
        if select.select([self.fd], [], [], seconds)[0]:
            try:
                data = os.read(self.fd, 65536)
            except BlockingIOError:
                return
            if not data:
                raise OSError("USB serial device disconnected")
            remaining = memoryview(data)
            while remaining:
                count = self.log.write(remaining)
                if not count:
                    raise OSError("serial log write made no progress")
                remaining = remaining[count:]
            self.pending.extend(data)
            self.last_rx = time.monotonic()
            queries = (self.query_tail + data).count(b"\x1b[6n")
            self.query_tail = data[-3:] if len(data) >= 3 else (self.query_tail + data)[-3:]
            for _ in range(queries):
                self.send(b"\x1b[24;1R")
        if time.monotonic() - self.last_status >= 10:
            self.status(self.report["stage"])

    def wait(self, pattern, seconds):
        pattern = re.compile(pattern) if isinstance(pattern, bytes) else pattern
        deadline = time.monotonic() + seconds
        while True:
            match = pattern.search(self.pending)
            if match:
                result = bytes(self.pending[:match.end()])
                del self.pending[:match.end()]
                return result
            if time.monotonic() >= deadline:
                raise TimeoutError(f"timed out in {self.report['stage']}; see serial.log")
            if (self.report["stage"] != "waiting-for-power-on"
                    and time.monotonic() - self.last_rx >= self.idle_timeout):
                raise TimeoutError(f"serial input stopped for {self.idle_timeout:g}s in {self.report['stage']}")
            self.pump(min(0.1, max(0, deadline - time.monotonic())))

    def drain(self, seconds):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            self.pump(min(0.05, max(0, deadline - time.monotonic())))

    def command(self, text, expected=None):
        self.report.setdefault("uboot_commands", []).append(text)
        self.send(text.encode() + b"\r")
        reply = self.wait(PROMPT, 15)
        if COMMAND_ERROR.search(reply) or (expected is not None and expected not in reply):
            raise RuntimeError(f"U-Boot command failed: {text}; reply: {reply[-400:]!r}")
        return reply

    def run(self, baud, boot_timeout):
        self.status("waiting-for-power-on")
        boot = self.wait(re.compile(rb"Hit any key to stop autoboot|(?:^|[\r\n])=> "), boot_timeout)
        if b"Pinebook Pro" not in boot:
            raise RuntimeError("U-Boot output did not identify a Pinebook Pro; no boot commands sent")
        self.send(b"\r")
        self.drain(0.2)
        self.pending.clear()  # Ignore the empty-command prompt, retaining its raw log.
        self.status("configuring-uboot")
        self.command("setenv stdout serial,vidconsole")
        self.command("setenv stderr serial,vidconsole")
        if baud != 1500000:
            self.send(f"setenv baudrate {baud}\r".encode())
            self.wait(f"Switch baudrate to {baud}".encode(), 5)
            self.drain(0.15)  # U-Boot waits 50 ms before and after serial_setbrg().
            SERIAL.configure_serial(self.fd, baud)
            self.send(b"\r")
            self.wait(PROMPT, 10)
        self.report["runtime_baud"] = baud
        self.command("mmc dev 1", b"mmc1 is current device")
        self.command("mmc rescan")
        self.command("fatload mmc 1:2 0x02080000 EFI/BOOT/BOOTAA64.EFI", b"bytes read")
        self.command("fatload mmc 1:2 0x01f00000 rk3399-pinebook-pro.dtb", b"bytes read")
        self.command("fdt addr 0x01f00000")
        self.command(f"fdt set /chosen stdout-path serial2:{baud}n8")
        self.report["runtime_dtb_stdout"] = f"serial2:{baud}n8"
        self.status("starting-efi")
        self.send(b"bootefi 0x02080000 0x01f00000\r")
        self.wait(b"Press e to edit boot environment", 30)
        self.send(b"\r")
        self.status("live-copy-and-kernel-boot")
        self.wait(b"redox login:", boot_timeout)
        self.report["login_prompt_reached"] = True
        self.status("logging-in")
        self.send(b"root\r")
        self.wait(re.compile(rb"[Pp]assword:"), 30)
        self.send(b"password\r")
        self.wait(re.compile(rb"root[^\r\n]*# "), 30)
        self.report["serial_login_verified"] = True
        self.status("running-command-checks")
        started = time.monotonic()
        self.send(b"ls && uname -a && sleep 2 && printf '%s_%s\\n' PBP HW_OK\r")
        done = re.compile(rb"PBP_HW_OK\r*\n|UNHANDLED EXCEPTION[^\r\n]*NAME /usr/bin/(?:ls|uname|sleep|printf)|KERNEL PANIC")
        reply = self.wait(done, 45)
        if b"PBP_HW_OK" not in reply:
            raise RuntimeError("userspace command faulted; see serial.log")
        elapsed = time.monotonic() - started
        if elapsed < 2:
            raise RuntimeError("success marker arrived before the two-second sleep completed")
        self.report["command_elapsed_seconds"] = round(elapsed, 3)
        self.report["ls_uname_sleep_verified"] = True
        self.status("passed")

    def close(self):
        os.fsync(self.log.fileno())
        self.log.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    stable = "/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0"
    parser.add_argument("--serial", default=stable if Path(stable).exists() else "/dev/ttyUSB0")
    parser.add_argument("--image", type=Path, default=ROOT / ".build/signal-return-boot/redox-pinebookpro-live.img")
    parser.add_argument("--flash", type=Path, help="write and verify the already-confirmed spare card (requires sudo)")
    parser.add_argument("--takeover", action="store_true", help="stop picocom/our raw capture on this exact serial device")
    parser.add_argument("--watch", action="store_true", help="keep rearming for power cycles and USB reconnects until Ctrl-C")
    parser.add_argument("--baud", type=int, default=115200, choices=(115200, 1500000))
    parser.add_argument("--boot-timeout", type=float, default=600)
    parser.add_argument("--serial-idle-timeout", type=float, default=30)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if not args.image.is_file() or args.boot_timeout <= 0 or args.serial_idle_timeout <= 0:
        parser.error("a regular image file and a positive boot timeout are required")
    if args.watch:
        if args.flash:
            parser.error("--watch is for repeated boot tests; use --flash for a single write/verify/test cycle")
        return watch(args)
    output = args.output or ROOT / ".build/auto-hardware" / datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%fZ")
    output = output.resolve()
    created = []
    parent = output
    while not parent.exists():
        created.append(parent)
        parent = parent.parent
    output.mkdir(parents=True, exist_ok=False)
    sudo_owner = (int(os.environ["SUDO_UID"]), int(os.environ["SUDO_GID"])) if os.geteuid() == 0 and os.environ.get("SUDO_UID") else None
    if sudo_owner:
        for directory in created:
            os.chown(directory, *sudo_owner)
    report = {"status": "running", "stage": "opening-serial", "image": str(args.image.resolve()),
              "source_image_sha256": digest(args.image), "card_image_verified_by_this_run": False,
              "serial_device": args.serial,
              "physical_pinebookpro_test": True, "persistent_firmware_changes": False}
    fd = None
    saved = None
    session = None
    stdout_flags = fcntl.fcntl(1, fcntl.F_GETFL)
    os.set_blocking(1, False)
    try:
        if args.takeover:
            report["stopped_capture_pids"] = stop_previous_captures(args.serial)
        fd = os.open(args.serial, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise RuntimeError("serial port is locked; use --takeover or close the other capture")
        saved = SERIAL.configure_serial(fd, 1500000)
        termios.tcflush(fd, termios.TCIFLUSH)
        if args.flash:
            report["stage"] = "flashing-spare-card"
            notice(f"Writing {args.image} to the confirmed spare {args.flash}; full readback follows.")
            report["card_readback_sha256"] = flash_spare(args.image, args.flash)
            report["card_image_verified_by_this_run"] = True
            report["card_device"] = str(args.flash)
            notice("Card written and verified. Move it to the powered-off Pinebook Pro.")
        drop_sudo_privileges()
        session = Session(fd, output, report, args.serial_idle_timeout)
        notice("Power on the Pinebook Pro. Boot, login and checks are automatic.")
        session.run(args.baud, args.boot_timeout)
        report["status"] = "passed"
    except (OSError, RuntimeError, TimeoutError, subprocess.SubprocessError, KeyboardInterrupt) as error:
        report["status"] = "failed"
        report["error"] = str(error) or type(error).__name__
    finally:
        if session:
            session.status(report["stage"])
            session.close()
        if fd is not None:
            if saved is not None:
                try:
                    termios.tcsetattr(fd, termios.TCSANOW, saved)
                except OSError:
                    pass
            os.close(fd)
        report["time_utc"] = datetime.now(timezone.utc).isoformat()
        (output / "result.json").write_text(json.dumps(report, indent=2) + "\n")
        if sudo_owner and os.geteuid() == 0:
            os.chown(output / "result.json", *sudo_owner)
        if report.get("error"):
            notice(f"FAILED: {report['error']}")
        try:
            os.write(1, f"{report['status'].upper()}: {output / 'result.json'}\n".encode())
        except (BlockingIOError, BrokenPipeError):
            pass
        fcntl.fcntl(1, fcntl.F_SETFL, stdout_flags)
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
