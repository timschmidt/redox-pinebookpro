"""Use fresh keyboard and disk traffic to check USB hosts across PSCI wake."""
from pathlib import Path
import re
import secrets
import tempfile
import time

from qemu_monitor import Monitor

RETURN = b"suspend: back from SYSTEM_SUSPEND: Ok(())"
INITIAL = b"keyboard LEDs: output report [00] accepted"
ON = b"Caps Lock LED on"
OFF = b"Caps Lock LED off"
READ = b"\nPBP_USB_READ\n"


class UsbHosts(Monitor):
    """Drive the guest one suspend at a time. Never retry a suspend write."""

    def __init__(self, stream, slots, cycles, count, cycle):
        super().__init__(stream)
        self.slots = slots
        self.xhci = len(slots) == 1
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
        self.edited = False
        self.marker = b"PBP_USB_SECTOR_" + secrets.token_hex(16).encode()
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

    def configure(self, log, send):
        # Log successful HID output reports for this VM boot only.
        if not self.edited and b"ENTER twice to boot" in log:
            send(b"DRIVER_USBHID_LOG_LEVEL=debug\r\r")
            self.edited = True

    def service(self, serial, send):
        now = time.monotonic()
        if now < self.next_action:
            return False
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
        if self.phase == "enumeration":
            if INITIAL not in log or b"SCSI initialized" not in log:
                return False
            if index and b"\nPBP_AWAKE\n" not in log:
                return False
            self.key("caps_lock")
            self.phase = "LED on"
            self.next_action = now + 0.2
        elif self.phase == "LED on" and ON in log:
            self.key("caps_lock")
            self.phase = "LED off"
            self.next_action = now + 0.3
        elif self.phase == "LED off" and OFF in log:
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
            hosts = [(storage, min(log.find(hid), log.index(superspeed)))]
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
        for event in (hid, disk, b"SCSI initialized", INITIAL, ON, OFF, self.marker, READ):
            if log.count(event) != 1:
                return False
        return (log.index(hid) < log.index(INITIAL) < log.index(ON) < log.index(OFF)
                < log.index(self.marker) < log.index(READ)
                and log.index(disk) < log.index(b"SCSI initialized") < log.index(self.marker))

    def shared_irq(self, serial):
        """Require three successful opens of the same level-high GIC SPI."""
        routes = []
        if self.xhci:
            return None
        for owner in ("nvmed", self.keyboard, self.storage):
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
        return (self.phase == "done" and len(logs) == self.cycles + 1
                and all(self.check_cycle(i, log) for i, log in enumerate(logs)))
