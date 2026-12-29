"""Drive the stock desktop image through QEMU's emulated USB keyboard and mouse."""
import json
from pathlib import Path
import re
import secrets
import tempfile
import time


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


class DesktopProbe:
    def __init__(self, stream, output):
        self.stream = stream
        self.output = output
        self.prefix = "/tmp/pbp" + secrets.token_hex(4)
        # The command alone crosses a 256-entry endpoint ring. Checking
        # every character catches missing or duplicated key reports.
        self.directory = self.prefix + "abcdefghijklmnopqrstuvwx" * 5
        self.todo = self.steps()
        self.ready_at = 0
        self.done = False

    def request(self, command, **args):
        msg = json.dumps({"execute": command, "arguments": args})
        self.stream.write(msg.encode() + b"\n")
        self.stream.flush()
        while True:
            reply = json.loads(self.stream.readline())
            if "error" in reply:
                raise ValueError(f"QMP {command}: {reply['error']}")
            if "return" in reply:
                return reply["return"]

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

    def key(self, code):
        self.request("send-key", keys=[{"type": "qcode", "data": code}], **{"hold-time": 40})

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

    def steps(self):
        if "QMP" not in json.loads(self.stream.readline()):
            raise ValueError("Expected a QMP greeting")
        self.request("qmp_capabilities")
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
        for _ in range(max(width, height) // 95 + 2):
            self.move(-95, 95)
            yield 0.06
        scale = height // 1600 + 1
        self.move(72 * scale, -24 * scale)
        yield 0.5
        for down in (True, False):
            self.request("input-send-event", events=[
                {"type": "btn", "data": {"button": "left", "down": down}}])
            yield 0.22
        yield 5
        for char in "mkdir " + self.directory:
            self.key({" ": "spc", "/": "slash"}.get(char, char))
            yield 0.14
        self.key("ret")
        yield 2
        self.frame("terminal")

    def service(self):
        """Advance at most one QMP step so serial I/O continues between keys."""
        if not self.done and time.monotonic() >= self.ready_at:
            try:
                self.ready_at = time.monotonic() + next(self.todo)
            except StopIteration:
                self.done = True

    def verification_command(self):
        return f"ls -ld {self.prefix}*; ps && ".encode()
