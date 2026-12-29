"""Drive the stock desktop image through QEMU's emulated USB keyboard and mouse."""
from pathlib import Path
import re
import secrets
import tempfile
import time

from qemu_monitor import Monitor


def user_process(serial, name):
    # Redox ps prints PID EUID EGID ... NAME, one row per thread.
    return re.search(rb"(?m)^\d+ +1000 +1000 +[^\n]*/usr/bin/" + name + rb"$", serial)


def failures(serial, directory):
    errors = []
    for device in (b"Keyboard", b"Mouse"):
        if b'USB HID driver: "QEMU USB ' + device + b'"' not in serial:
            errors.append(f"Missing QEMU USB {device.decode()} driver.")
    for event in (b"Lost event TRB", b"cannot set the keyboard LEDs"):
        if event in serial:
            errors.append(event.decode())
    for name in (b"launcher", b"orbterm"):
        if not user_process(serial, name):
            errors.append(f"No {name.decode()} running as user.")
    # The serial root shell only lists the path. The typed command must
    # actually have created it in the graphical user's session.
    if not re.search(rb"(?m)^d[rwx-]{9} +\d+ +user +user +[^\n]* "
                     + re.escape(directory.encode()) + rb"$", serial):
        errors.append("Missing directory created by typing in Orbital Terminal.")
    return errors


class DesktopProbe(Monitor):
    def __init__(self, stream, output, *, hotplug=False):
        super().__init__(stream)
        self.output = output
        self.prefix = "/tmp/pbp" + secrets.token_hex(4)
        # The command alone crosses a 256-entry endpoint ring. Checking
        # every character catches missing or duplicated key reports.
        self.hotplug = hotplug
        self.keyboards = 0
        self.directory = self.prefix + ("Z" if hotplug else "") + "abcdefghijklmnopqrstuvwx" * 5
        self.todo = self.steps()
        self.ready_at = 0
        self.done = False

    def frame(self, label):
        with tempfile.TemporaryDirectory(dir=self.output) as tmp:
            frame = Path(tmp).resolve() / "frame.ppm"
            self.request("screendump", filename=str(frame))
            with frame.open("rb") as data:
                if data.readline().strip() != b"P6":
                    raise ValueError("Expected a PPM screenshot from QEMU")
                width, height = map(int, data.readline().split())
            frame.replace(self.output / f"{label}.ppm")
            return width, height

    def login_ready(self):
        # The serial getty can be ready many seconds before Orbital. Look
        # for the stock blue background away from the cursor and login box.
        width, height = self.frame("login")
        with (self.output / "login.ppm").open("rb") as data:
            for _ in range(3):
                data.readline()
            start = data.tell()
            for row in (1, 3):
                for col in (1, 3):
                    data.seek(start + 3 * (width * (height * row // 4) + width * col // 4))
                    red, green, blue = data.read(3)
                    if not (red + 20 < green < blue):
                        return False
        return True

    def move(self, x, y):
        self.request("input-send-event", events=[
            {"type": "rel", "data": {"axis": axis, "value": amount}}
            for axis, amount in (("x", x), ("y", y))
        ])

    def terminal_target(self, scale):
        """Check for the stock Orbital pointer over the terminal launcher."""
        width, height = self.frame("pointer")
        with (self.output / "pointer.ppm").open("rb") as frame:
            for _ in range(3):
                frame.readline()
            pixels = frame.read()
        if len(pixels) != width * height * 3 or width < 90 * scale or height < 35 * scale:
            raise ValueError("Incomplete or undersized QEMU desktop screenshot")

        def pixel(x, y):
            offset = (y * width + x) * 3
            return pixels[offset:offset + 3]

        # The arrow has a black left edge and a white triangle. Check
        # several scanlines inside the target, allowing a few pixels of
        # rounding at the edge of the framebuffer.
        for y in range(height - 35 * scale, height - 13 * scale):
            for x in range(61 * scale, 83 * scale):
                if all(max(pixel(x, y + k + 1)) <= 75
                       and min(pixel(x + 1, y + k + 1)) >= 210
                       and min(pixel(x + k, y + k + 1)) >= 150
                       for k in range(2, 8)):
                    return True
        return False

    def replace_keyboard(self):
        # Type a capital with the old keyboard, then remove it without
        # sending a key-up to the guest. The new keyboard types lowercase.
        shift = {"type": "qcode", "data": "shift"}
        self.request("input-send-event", events=[{"type": "key", "data": {"key": shift, "down": True}}])
        yield 0.2
        self.key("z")
        yield 0.3
        self.request("device_del", id="kbd")
        yield 1
        self.request("device_add", driver="usb-kbd", bus="xhc.0", port="1", id="replacement")
        while self.keyboards < 2:
            yield 0.2
        yield 1

    def steps(self):
        self.negotiate()
        yield 3
        while not self.login_ready():
            yield 1
        yield 1
        # The default user has an empty password.
        self.key("ret")
        yield 9
        width, height = self.frame("desktop")
        # Pin the relative pointer against the lower left, then click
        # the first launcher after the menu, the stock Orbital Terminal.
        scale = height // 1600 + 1
        for attempt in range(3):
            for _ in range(max(width, height) // 95 + 2):
                self.move(-95, 95)
                yield 0.08
            # Allow the guest to consume the relative movement before
            # reversing direction. Pending reports may be coalesced.
            yield 0.5
            self.move(72 * scale, -24 * scale)
            yield 0.8 + attempt * 0.5
            if self.terminal_target(scale):
                break
        else:
            raise ValueError("Pointer did not reach the Orbital Terminal launcher")
        for down in (True, False):
            self.request("input-send-event", events=[
                {"type": "btn", "data": {"button": "left", "down": down}}])
            yield 0.22
        yield 5
        for char in "mkdir " + self.directory:
            if char == "Z":
                yield from self.replace_keyboard()
                continue
            self.key({" ": "spc", "/": "slash"}.get(char, char))
            yield 0.14
        self.key("ret")
        yield 2
        self.frame("terminal")

    def service(self, serial=b""):
        """Advance at most one QMP step so serial I/O continues between keys."""
        if self.hotplug:
            self.keyboards = serial.count(b'USB HID driver: "QEMU USB Keyboard"')
        if not self.done and time.monotonic() >= self.ready_at:
            try:
                self.ready_at = time.monotonic() + next(self.todo)
            except StopIteration:
                self.done = True

    def verification_command(self):
        return f"ls -ld {self.prefix}*; ps && ".encode()
