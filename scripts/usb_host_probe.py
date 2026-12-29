"""Use fresh keyboard and disk traffic to check USB hosts across PSCI wake."""
from contextlib import contextmanager
import json
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import time

from qemu_monitor import Monitor

RETURN = b"suspend: back from SYSTEM_SUSPEND: Ok(())"
SPAWN_FAILED = re.compile(
    rb"(?:cannot start|failed to spawn) (?:/usr/lib/drivers/)?(usbhidd|usbscsid)\b"
)
INITIAL = b"keyboard LEDs: output report [00] accepted"
LOCKED = b"keyboard LEDs: output report [02] accepted"
ON = b"Caps Lock LED on"
OFF = b"Caps Lock LED off"
READ = b"\nPBP_USB_READ\n"


LED = re.compile(rb"Caps Lock LED (?:on|off)(?=\n)")


def caps_plan(index):
    # Leave Caps Lock enabled through the first reset. Check both
    # values at every generation and finish with the lock off.
    if index == 0:
        return INITIAL, [ON, OFF, ON]
    if index == 1:
        return LOCKED, [OFF, ON, OFF]
    return INITIAL, [ON, OFF]


def settings(polling):
    return b"DRIVER_USBHID_LOG_LEVEL=debug\n" + (b"DRIVER_DISABLE=xhcid-irq\n" if polling else b"")


@contextmanager
def usb_image(source, output, polling=False):
    """Install test settings in a private copy of the boot partition."""
    from board_image import fat
    from persistent_image import partitions

    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        image = Path(tmp).resolve() / "usb-boot.img"
        subprocess.run(["cp", "--reflink=auto", "--sparse=always", "--", source, image], check=True)
        image.chmod(0o600)
        table = json.loads(subprocess.check_output(["sfdisk", "--json", image]))["partitiontable"]
        offsets = partitions(table, image.stat().st_size)
        esp = f"{image}@@{offsets['EFI']}"
        env = image.with_name("env")
        data = settings(polling)
        env.write_bytes(data)
        root = fat(esp, "mdir", "-b", "::/").lower().splitlines()
        if b"::/redox/" not in root:
            fat(esp, "mmd", "::/redox")
        elif b"::/redox/env" in fat(esp, "mdir", "-b", "::/redox/").lower().splitlines():
            raise ValueError("USB tests require an image without an existing EFI redox/env")
        fat(esp, "mcopy", env, "::/redox/env")
        if fat(esp, "mcopy", "::/redox/env", "-") != data:
            raise ValueError("USB boot settings did not read back")
        yield image


class UsbHosts(Monitor):
    """Drive the guest one suspend at a time. Never retry a suspend write."""

    def __init__(self, stream, slots, cycles, count, cycle, *, polling=False):
        super().__init__(stream)
        self.slots = slots
        self.xhci = len(slots) == 1
        self.polling = polling
        if self.xhci:
            self.keyboard = self.storage = f"usb.pci-0000-00-{slots[0]:02x}.0_xhci"
            self.disk_port = 2
        else:
            self.keyboard = f"usb.pci-0000-00-{slots[0]:02x}.0_ohci"
            self.storage = f"usb.pci-0000-00-{slots[1]:02x}.0_ehci"
            self.disk_port = 1
        self.cycles = cycles
        self.count = count
        self.cycle = cycle
        self.generation = 0
        self.marker = b"PBP_USB_SECTOR_" + secrets.token_hex(16).encode()
        self.led_keys = 0
        self.phase = "start"
        self.next_action = 0

    def devices(self, channels, output):
        temp = channels.enter_context(tempfile.TemporaryDirectory(dir=output))
        disk = Path(temp).resolve() / "usb.raw"
        with disk.open("xb") as f:
            f.write(b"." * (510 - len(self.marker)) + b"\n" + self.marker + b"\n")
            f.truncate(8 << 20)
        if self.xhci:
            hosts = ["-device", f"qemu-xhci,id=xhc,addr=0x{self.slots[0]:x}",
                     "-device", "usb-kbd,bus=xhc.0,port=1"]
            bus = "xhc"
        else:
            hosts = [
                "-device", f"pci-ohci,id=oh,addr=0x{self.slots[0]:x}",
                "-device", "usb-kbd,bus=oh.0,port=1",
                "-device", f"usb-ehci,id=eh,addr=0x{self.slots[1]:x}",
            ]
            bus = "eh"
        return hosts + [
            "-drive", "if=none,id=usbtest,format=raw,readonly=on,file=" + str(disk).replace(",", ",,"),
            "-device", f"usb-storage,bus={bus}.0,port={self.disk_port},drive=usbtest,removable=off",
        ]

    def service(self, serial, send):
        now = time.monotonic()
        if now < self.next_action:
            return False
        if failed := SPAWN_FAILED.search(serial):
            generation = serial.count(RETURN, 0, failed.start())
            raise ValueError(f"Failed to start {failed[1].decode()} in USB generation {generation}")
        if self.xhci and b"Error: failed to get report" in serial:
            raise ValueError("HID report stream failed during USB reset")
        if self.phase == "start":
            self.negotiate()
            self.phase = "enumeration"
        index = serial.count(RETURN)
        if index != self.generation:
            if index != self.generation + 1 or self.phase != "resume" or index > self.cycles:
                raise ValueError("Unexpected USB suspend sequence")
            self.generation = index
            self.phase = "enumeration"
        log = serial.rsplit(RETURN, 1)[-1]
        if b"controller offline after resume" in log or b"cannot set the keyboard LEDs" in log:
            raise ValueError("USB controller or LED request failed")
        initial, plan = caps_plan(index)
        if self.phase == "enumeration":
            if (LOCKED if initial == INITIAL else INITIAL) in log:
                raise ValueError(f"Caps Lock state lost in generation {index}")
            if initial not in log or b"SCSI initialized" not in log:
                return False
            if index and b"\nPBP_AWAKE\n" not in log:
                return False
            self.phase = "LED"
            self.led_keys = 0
        if self.phase == "LED":
            reports = LED.findall(log)
            if reports != plan[:len(reports)] or len(reports) > self.led_keys:
                raise ValueError(f"Unexpected Caps Lock transition in generation {index}")
            if len(reports) < self.led_keys:
                return False
            if self.led_keys < len(plan):
                self.key("caps_lock")
                self.led_keys += 1
                self.next_action = now + 0.25
                return False
            path = f"/scheme/disk.usb-{self.storage}+{self.disk_port}-scsi/0"
            command = f"dd if={path} bs=512 count=1 && printf '%s_%s\\n' PBP USB_READ".encode()
            send(command + b"\r")
            self.phase = "sector"
        elif self.phase == "sector" and READ in log:
            if not self.check_cycle(index, log):
                raise ValueError(f"Missing USB evidence in resume generation {index}")
            if index == self.cycles:
                self.phase = "done"
                return True
            prefix = self.count if not index else b""
            send(prefix + self.cycle.removesuffix(b" && ") + b"\r")
            self.phase = "resume"
        return False

    def check_cycle(self, generation, log):
        keyboard, storage = self.keyboard, self.storage
        hid = f"USB HID driver spawned with scheme `{keyboard}`".encode()
        disk = f"USB SCSI driver spawned with scheme `{storage}`".encode()
        if self.xhci:
            # On qemu-xhci the four SuperSpeed ports precede the four
            # companion ports. The keyboard on connector 1 uses port 5.
            hid += b", port 5,"
            disk += b", port 2,"
            superspeed = f"{storage}: port 2 speed ID 4\n".encode()
            if log.count(superspeed) != 1 or log.index(superspeed) >= log.find(disk):
                return False
            irq = f"{storage}: completion interrupt in generation {generation}\n".encode()
            first = min(log.find(hid), log.index(superspeed))
            if self.polling:
                if irq in log or f"{storage}: using PCI interrupt ".encode() in log:
                    return False
                if not generation and f"{storage}: polling event ring\n".encode() not in log:
                    return False
            elif log.count(irq) != 1:
                return False
            else:
                first = min(first, log.index(irq))
            hosts = [(storage, first)]
        else:
            hosts = []
            for host, driver in ((keyboard, hid), (storage, disk)):
                irq = f"{host}: completion interrupt in generation {generation}\n".encode()
                if log.count(irq) != 1:
                    return False
                hosts.append((host, min(log.find(driver), log.index(irq))))
        for host, first_event in hosts:
            if generation:
                restored = f"{host}: host controller restored for resume {generation}\n".encode()
                if log.count(restored) != 1 or log.index(restored) >= first_event:
                    return False
        initial, plan = caps_plan(generation)
        for event in (hid, disk, b"SCSI initialized", initial, self.marker, READ):
            if log.count(event) != 1:
                return False
        reports = list(LED.finditer(log))
        if ([m[0] for m in reports] != plan
                or (LOCKED if initial == INITIAL else INITIAL) in log):
            return False
        return (log.index(hid) < log.index(initial) < reports[0].start()
                < reports[-1].start() < log.index(self.marker) < log.index(READ)
                and log.index(disk) < log.index(b"SCSI initialized") < log.index(self.marker))

    def shared_irq(self, serial):
        """Require each controller to open the same level-high GIC SPI."""
        routes = []
        for owner in dict.fromkeys(("nvmed", self.keyboard, self.storage)):
            label = re.escape(owner.encode())
            entries = re.findall(rb"(?:^| )" + label + rb": using PCI interrupt "
                                 rb"\(phandle (\d+), \[0, (\d+), 4\]\)\n", serial, re.M)
            if len(entries) != 1:
                return None
            routes.append(entries[0])
        if len(set(routes)) == 1:
            return 32 + int(routes[0][1])
        return None

    def verified(self, serial):
        logs = serial.split(RETURN)
        return (self.phase == "done" and not SPAWN_FAILED.search(serial)
                and len(logs) == self.cycles + 1
                and all(self.check_cycle(i, log) for i, log in enumerate(logs)))
