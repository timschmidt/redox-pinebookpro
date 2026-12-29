#!/usr/bin/env python3
"""Boot the port's disk image in QEMU and verify serial login and timer wakeup."""
import argparse
from contextlib import ExitStack
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import shutil
import socket
import stat
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
PARK_CYCLES = 2
SUSPEND_CYCLES = 2
TOOLCHAIN_MARKERS = (b"PBP_TOOLS_START", b"PBP_C_OK", b"PBP_CXX_OK",
                     b"PBP_RUST_OK", b"PBP_TOOLS_DONE")


def toolchain_media(script):
    """Pad only with newlines so the guest can read whole disk blocks into bash."""
    blocks = (len(script) + 4095) // 4096
    return script.ljust(blocks * 4096, b"\n"), blocks


def toolchain_verified(serial):
    """Only accept one ordered run. A shell echo or a partial build isn't enough."""
    markers = [line for line in serial.splitlines() if line in TOOLCHAIN_MARKERS]
    return tuple(markers) == TOOLCHAIN_MARKERS


class IrqProbe:
    """Drive a dedicated diagnostic guest through QEMU's private qtest channel."""

    # On virt the distributor starts at 0x08000000. Trigger interrupts via
    # GICD_ISPENDR and independently observe masking via GICD_ISENABLER.
    GICD = 0x08000000
    BARRIER = 286
    IDS = (223, 224, 255, 256, 287)
    PHASES = ("ARM", "HELD", "READY", "CLOSED")

    def __init__(self, channel, gic_version, cpus):
        self.channel = channel
        self.split_eoi = gic_version == "3"
        self.gic = f"/machine/unattached/device[{cpus}]"
        phases = self.PHASES if self.split_eoi else ("ARM", "HELD", "LOW", "READY", "END", "CLOSED")
        self.steps = [(phase, irq) for irq in self.IDS for phase in phases]
        self.index = 0

    def command(self, request):
        self.channel.write(request.encode() + b"\n")
        self.channel.flush()
        reply = self.channel.readline(128).split()
        if reply[:1] != [b"OK"]:
            raise ValueError(f"qtest {request} failed with {reply}")
        return int(reply[1], 0) if len(reply) == 2 else None

    def check_state(self, irq, enabled, active):
        for offset, name, expected in [(0x100, "enabled", enabled), (0x300, "active", active)]:
            word = self.command(f"readl {self.GICD + offset + 4 * (irq // 32):#x}")
            if word is None or bool(word & (1 << (irq % 32))) != expected:
                raise ValueError(f"IRQ {irq} expected {name}={expected}, got register {word}")

    def pend(self, irq):
        reg = self.GICD + 0x200 + 4 * (irq // 32)
        self.command(f"writel {reg:#x} {1 << (irq % 32):#x}")

    def service(self, serial, send):
        if self.index == len(self.steps):
            return
        phase, irq = self.steps[self.index]
        if f"\nPBP_IRQ_{phase} {irq}\n".encode() not in serial:
            return
        if not self.split_eoi:
            # GICv2 has CPU-banked distributor access. Use the external
            # SPI pins instead of issuing CPU-less qtest MMIO requests.
            if phase in ("ARM", "READY", "LOW", "END"):
                level = int(phase in ("ARM", "READY"))
                self.command(f"set_irq_in {self.gic} unnamed-gpio-in {irq - 32} {level}")
            if phase not in ("ARM", "READY"):
                send(b"go\r")
            self.index += 1
            return
        if self.index == 0:
            typer = self.command(f"readl {self.GICD + 4:#x}")
            if typer is None or ((typer & 31) + 1) * 32 != 288:
                raise ValueError("IRQ test requires a 288-line virt GIC")
        # GICv3 drops priority and keeps the SPI active until the final
        # ACK. GICv2 masks it and completes EOI on the interrupting CPU.
        active = phase == "HELD"
        self.check_state(irq, phase in ("ARM", "READY") or active, active)
        if phase != "CLOSED":
            self.pend(irq)
        if phase in ("HELD", "CLOSED"):
            self.check_state(self.BARRIER, True, False)
            self.pend(self.BARRIER)
        self.index += 1

    def verified(self, serial):
        markers = re.findall(rb"^PBP_IRQ_([A-Z]+) (\d+)$", serial, re.MULTILINE)
        return (self.index == len(self.steps) and serial.count(b"\nPBP_IRQ_OK\n") == 1
                and [(p.decode(), int(i)) for p, i in markers] == self.steps)


class FreezeProbe(IrqProbe):
    """Check timer wake, an early SPI wake and timer wake again."""

    def __init__(self, channel, gic_version, cpus):
        super().__init__(channel, gic_version, cpus)
        self.steps = [(b"suspend: freeze timeout=5 wake=Some(287)", 1),
                      (b"suspend: freeze ended by interrupt", 0)]
        self.aps = cpus - 1

    def service(self, serial, send):
        if self.index == len(self.steps):
            return
        marker, level = self.steps[self.index]
        if marker not in serial:
            return
        if level:
            # Let the BSP finish parking and enter WFI before asserting
            # the final SPI on the 288-line virt controller.
            time.sleep(0.45)
        self.command(f"set_irq_in {self.gic} unnamed-gpio-in 255 {level}")
        self.index += 1

    @staticmethod
    def measurements(serial):
        return re.findall(rb"suspend: freeze ended by (\w+) after (\d+) ms, (\d+) waits, "
                          rb"(\d+) of (\d+) CPUs restarted", serial)

    def verified(self, serial):
        wakes = self.measurements(serial)
        if (self.index != 2 or [w[0] for w in wakes] != [b"timer", b"interrupt", b"timer"]
                or b"\nPBP_RESUMES\n0\n" not in serial
                or b"stuck at stage" in serial or b"SYSTEM_SUSPEND entry=" in serial):
            return False
        for cause, ms, waits, up, total in wakes:
            if int(up) != self.aps or int(total) != self.aps or not 1 <= int(waits) <= 300:
                return False
            # A deadline-only request should enter WFI once on virt.
            # Allow a few spurious returns, but reject a 20 ms poll loop.
            if cause == b"timer" and (not 1000 <= int(ms) < 2500 or int(waits) > 4):
                return False
            if cause == b"interrupt" and not 1 <= int(ms) < 4500:
                return False
        return True


class OwnedWakeProbe(FreezeProbe):
    """Exercise WFI with a driver listening on two level-triggered lines."""

    def __init__(self, channel, gic_version, cpus):
        super().__init__(channel, gic_version, cpus)
        self.steps[1] = (b"\nPBP_WAKE_HELD\n", 0)

    def service(self, serial, send):
        if self.index == len(self.steps):
            return
        marker, level = self.steps[self.index]
        if marker not in serial:
            return
        if level:
            time.sleep(0.45)
        if self.split_eoi:
            # Inspect the two priority bytes in a single distributor read.
            # Check restoration while both IRQs are still owned by the guest.
            priorities = self.command(f"readl {self.GICD + 0x400 + 284:#x}")
            expected = 0x40A0 if level else 0xA0A0
            if priorities is None or priorities >> 16 != expected:
                raise ValueError(f"unexpected wake interrupt priorities {priorities!r}")
        for pin in (254, 255):
            if not level and self.split_eoi:
                self.check_state(pin + 32, True, True)
            self.command(f"set_irq_in {self.gic} unnamed-gpio-in {pin} {level}")
            if level and pin == 254:
                # A non-wake SPI at ordinary priority must not keep WFI returning.
                time.sleep(0.15)
        if not level:
            send(b"go\r")
        self.index += 1

    def verified(self, serial):
        return (super().verified(serial)
                and int(self.measurements(serial)[1][2]) <= 4
                and re.findall(rb"^PBP_WAKE_(\w+)$", serial, re.MULTILINE)
                == [b"HELD", b"DELIVERED"])


def nvme_access_command(device, sibling_size):
    """Probe the standard three-partition image while RedoxFS holds its root."""
    def read(suffix):
        return b"dd if=" + device + suffix + b" bs=512 count=1 of=/dev/null"

    return (b"printf '%s_%s\\n' PBP ACCESS && stat -c '%s' " + device + b" " + device + b"p2 "
            b"|| echo STAT_FAILED && " + read(b"") + b" || echo BUSY_DISK && "
            + read(b"p2") + b" || echo BUSY_ROOT && " + read(b"p0")
            + b" && printf '%s_%s\\n' PBP ACCESS_END && "
            + b"dd if=" + device + b"p0 bs=1 skip=" + str(sibling_size - 1).encode()
            + b" count=2 of=/dev/null || echo EOF_FAILED && printf '%s_%s\\n' PBP EOF_END && ")


def nvme_access_verified(serial, device, sizes):
    _, start, rest = serial.partition(b"\nPBP_ACCESS\n")
    output, end, rest = rest.partition(b"\nPBP_ACCESS_END\n")
    edge, finish, _ = rest.partition(b"\nPBP_EOF_END\n")
    if not start or not end or not finish:
        return False
    lines = output.splitlines()
    expected = [str(size).encode() for size in sizes]
    for path, marker in [(device, b"BUSY_DISK"), (device + b"p2", b"BUSY_ROOT")]:
        expected += [b"dd: failed to open '" + path + b"': No record locks available", marker]
    return (lines[:len(expected)] == expected and output.count(b"512 bytes copied") == 1
            and lines[-1].startswith(b"512 bytes copied")
            and edge.startswith(b"1+0 records in\n1+0 records out\n1 byte copied")
            and b"EOF_FAILED" not in edge and b"dd:" not in edge)


def nvme_error_verified(serial, healthy, failed, mode):
    """Require a real failed read and a surviving, independently listed root."""
    before, start, rest = serial.partition(b"\nPBP_DISKS\n")
    schemes, end, _ = rest.partition(b"\nPBP_DISKS_END\n")
    healthy, failed = healthy.encode(), failed.encode()
    # The ACPI boot console can replay early log records. Collapse
    # identical lines including their timestamps, keeping distinct retries.
    records = set(before.splitlines())

    def once(needle):
        return sum(needle in line for line in records) == 1

    if not (start and end and b"Serial: PBPFAIL" in before
            and once(b"nvmed: first read OK on " + healthy + b"/1")
            and healthy in schemes.splitlines()):
        return False
    offline = b"nvmed: " + failed + b" offline: "
    published = failed in schemes.splitlines()
    if mode == "timeout":
        return not published and once(offline + b"first read timed out")
    if mode == "metadata":
        if not (once(b"nvmed: namespace 1: unsupported metadata")
                and once(b"NSID: 2 Size: 2048 Capacity: 2048")
                and b"command NvmeCmd {" not in before
                and b"nvmed: first read OK on " + failed + b"/1" not in before):
            return False
    elif not (once(b"nvmed: " + failed + b"/1 first read failed: Err(")
              and once(b"command NvmeCmd {") and b"} failed with status " in before):
        return False
    if mode in ("mixed", "metadata"):
        return (published and once(b"nvmed: first read OK on " + failed + b"/2")
                and offline not in before and b"\nPBP_NS_MISSING\n" in rest
                and b"\n4096 bytes " in rest and b"\nPBP_NS_OK\n" in rest)
    return not published and once(offline + b"no readable namespaces")


def package_inventory(serial):
    """Read just the numbered rows emitted by pkg list between shell markers."""
    start = b"\nPBP_PACKAGES\n"
    end = b"\nPBP_PACKAGES_END\n"
    if serial.count(start) != 1 or serial.count(end) != 1:
        return None
    block, found, _ = serial.split(start)[1].partition(end)
    rows = re.findall(rb"^(\d+): ([a-zA-Z0-9_.+-]+)$", block, re.MULTILINE)
    names = [name.decode("ascii") for _, name in rows]
    if (not found or [int(n) for n, _ in rows] != list(range(1, len(names) + 1))
            or len(names) != len(set(names))
            or not {"base", "kernel", "pkgutils", "relibc"} <= set(names)):
        return None
    return sorted(names)


def suspend_steps(device):
    """Require firmware entry, a new generation and fresh block I/O twice."""
    # Device drivers can log between any two commands. Keep the value
    # on the same output line as its label and hide the label from echo.
    count = b"printf '%s_%s=%s\\n' PBP GENERATION \"$(cat /scheme/sys/resume_count)\" && "
    cycle = (b"printf mem | cat > /scheme/sys/suspend && " + count
             + b"sleep 1 && dd if=" + device + b"p0 bs=512 count=1 of=/dev/null && "
             + b"printf '%s_%s\\n' PBP AWAKE && ")
    return count, cycle


def suspend_command(device):
    count, cycle = suspend_steps(device)
    return count + cycle * SUSPEND_CYCLES


def nvme_resume_verified(serial):
    """A still-powered QEMU device must not hide missing queue recovery."""
    prefix = b"nvmed: restored controller and namespaces for resume "
    if serial.count(prefix) != SUSPEND_CYCLES or b"nvmed: offline after resume" in serial:
        return False
    remaining = serial
    for generation in range(1, SUSPEND_CYCLES + 1):
        _, start, remaining = remaining.partition(b"suspend: back from SYSTEM_SUSPEND: Ok(())")
        cycle, awake, remaining = remaining.partition(b"\nPBP_AWAKE\n")
        queues = cycle.find(b"nvmed: I/O queue entries SQ=")
        ready = cycle.find(prefix + str(generation).encode() + b"\n")
        read = cycle.find(b"512 bytes copied")
        if not start or not awake or not 0 <= queues < ready < read:
            return False
    return True


def suspend_times(serial, cpus):
    """Counter intervals on QEMU can be zero. Validate the entire sequence."""
    if (cpus < 2 or b"NOTICE:  BL31:" not in serial
            or b"using smc conduit from device tree" not in serial
            or serial.splitlines().count(b"PBP_AWAKE") != SUSPEND_CYCLES
            or b"stuck at stage" in serial or b"CPU_OFF timeout" in serial):
        return None
    for event in (b"SYSTEM_SUSPEND entry=", b"resume entry reached", b"back from SYSTEM_SUSPEND",
                  b"suspend: resumed after "):
        if serial.count(event) != SUSPEND_CYCLES:
            return None
    parts = serial.split(b"\nPBP_GENERATION=")
    if len(parts) != SUSPEND_CYCLES + 2:
        return None
    elapsed = []
    for index, log in enumerate(parts[1:]):
        if not log.startswith(str(index).encode() + b"\n"):
            return None
        if index:
            transfer, done, log = log.partition(b"\nPBP_AWAKE\n")
            if not done or b"512 bytes copied" not in transfer:
                return None
        if index == SUSPEND_CYCLES:
            if b"PBP_ACCESS" not in log.splitlines():
                return None
            break
        match = re.search(
            rb"suspend: SYSTEM_SUSPEND entry=0x[1-9a-f][0-9a-f]* ctx=0x[1-9a-f][0-9a-f]*\n"
            rb".*?suspend: resume entry reached \(0\)\n"
            rb".*?suspend: back from SYSTEM_SUSPEND: Ok\(\(\)\)\n"
            rb".*?suspend: resumed after (\d+) ms of counter time; (\d+) of (\d+) CPUs restarted", log, re.S)
        if not match or int(match[2]) != cpus - 1 or int(match[3]) != cpus - 1:
            return None
        elapsed.append(int(match[1]))
    return elapsed


def park_verified(serial, cpus, missed_ipi=False, delayed_off=False):
    """Each PSCI round trip must restore every AP and leave the system awake."""
    counts = re.findall(rb"suspend: park-test: (\d+) of (\d+) CPUs restarted", serial)
    aps = str(cpus - 1).encode()
    cancelled = b"suspend: park IPI timeout, cancelled before CPU_OFF"
    late = b"suspend: CPU_OFF timeout, %s of %s attempted, 0 refused, %s restarted" % (aps, aps, aps)
    marker = b"\nPBP_CANCELLED\n"
    fault = missed_ipi or delayed_off
    if (serial.count(cancelled) != int(missed_ipi)
            or serial.count(b"suspend: CPU_OFF timeout") != int(delayed_off)
            or serial.count(late) != int(delayed_off)
            or serial.count(marker) != int(fault)):
        return False
    timeout = cancelled if missed_ipi else late
    if fault and not serial.index(timeout) < serial.index(marker) < serial.find(b"suspend: park-test:"):
        return False
    return (cpus >= 2 and counts == [(aps, aps)] * PARK_CYCLES
            and b"\nPBP_RESUMES\n0\n" in serial
            and b"stuck at stage" not in serial and b"SYSTEM_SUSPEND entry=" not in serial)


def acpi_disk_gsi(serial, slot):
    """Return the unambiguous firmware route for a PCI function on QEMU virt."""
    address = f"0000:00:{slot:02x}.0".encode()
    pattern = rb"ACPI: PCI " + re.escape(address) + rb" pin [1-4] uses GSI (\d+)\b"
    routes = {int(m) for m in re.findall(pattern, serial)}
    if len(routes) == 1:
        gsi = routes.pop()
        if 32 <= gsi < 1020:
            return gsi
    return None


def shared_peers(serial, disk_slot, slots):
    gsi = acpi_disk_gsi(serial, disk_slot)
    return [name for name, slot in slots.items() if slot != disk_slot and gsi is not None
            and acpi_disk_gsi(serial, slot) == gsi]


def virtio_failures(serial, slots):
    """Check every requested function independently, even if /sys/log was replayed."""
    errors = []
    for device, slot in slots.items():
        if f"virtio: PCI 0000:00:{slot:02x}.0 using INTx".encode() not in serial:
            errors.append(f"Missing INTx setup for virtio-{device} in slot {slot}.")
    if "blk" in slots and b"virtio-blk: disk size:" not in serial:
        errors.append("Missing virtio block device capacity.")
    if "gpu" in slots and not re.search(rb"virtio-gpu: display 0 \([1-9]\d*x[1-9]\d*px\)", serial):
        errors.append("Missing active virtio display.")
    if "net" in slots and (b"virtio-net: device MAC is " not in serial
                           or b"dhcpd: eth0 configured" not in serial):
        errors.append("Missing virtio network adapter or DHCP lease.")
    return errors


def boot_failures(serial, yield_probe=False):
    """A successful login can coexist with panics, aborts and failed units."""
    errors = []
    for line in serial.splitlines():
        crash = b"[ProcMgr] CRASH DUMP:" in line
        if crash and yield_probe and b"(/usr/bin/port-yield-probe)" in line:
            continue  # the probe's deliberate BRK is checked separately
        unit_failed = b"init: " in line and b" failed with exit status:" in line
        if (crash or unit_failed or b"exited without notifying readiness" in line
                or b"panicked at " in line or b"KERNEL PANIC" in line
                or b"unexpected irq num " in line):
            errors.append(line.decode("utf-8", errors="replace"))
    return list(dict.fromkeys(errors))


def input_verified(log):
    lines = log.splitlines()
    return ([line for line in lines if line in (b"PBP_INPUT_CLOSE", b"PBP_INPUT_OK", b"PBP_SHELL_OK")]
            == [b"PBP_INPUT_CLOSE", b"PBP_INPUT_OK", b"PBP_SHELL_OK"])


def displayport_verified(log):
    """Require real guest output in order, before any transmitter access."""
    markers = (b"\nRK3399 DPTX firmware 3.1 verified\n",
               b"\nrk3399-dpd: open /scheme/power/displayport: No such device (os error 19)\n",
               b"\nPBP_NO_DPTX\n", b"\nPBP_SHELL_OK\n")
    start = 0
    for marker in markers:
        index = log.find(marker, start)
        if index < 0:
            return False
        start = index + len(marker) - 1
    return b"firmware_version=" not in log and b"UNHANDLED EXCEPTION" not in log


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", type=Path, default=ROOT / "redox/build/aarch64/minimal/harddrive.img")
    parser.add_argument("--firmware", type=Path,
                        help="EL3 flash.bin for --suspend-test or ordinary QEMU_EFI firmware")
    parser.add_argument("--qemu", default=os.environ.get("QEMU_AARCH64") or shutil.which("qemu-system-aarch64")
                        or str(ROOT / ".build/qemu-local/usr/bin/qemu-system-aarch64"))
    parser.add_argument("--output", type=Path, default=ROOT / ".build/redox-qemu")
    parser.add_argument("--seconds", type=int,
                        help="wall time limit (90 s, 200 s for desktop/USB, 900 s for --compiler-test)")
    parser.add_argument("--gic-version", choices=("2", "3"), default="3")
    parser.add_argument("--acpi", choices=("off", "on"), default="off")
    parser.add_argument("--pci-slot", type=int, default=1,
                        help="root PCI slot for the disk (1 through 31)")
    parser.add_argument("--disk", choices=("nvme", "virtio"), default="nvme",
                        help="emulate NVMe or virtio-blk PCI storage with INTx")
    parser.add_argument("--virtio-net", action="store_true",
                        help="require DHCP on a restricted user-mode virtio NIC")
    parser.add_argument("--virtio-gpu", action="store_true",
                        help="require the virtio GPU driver to report an active display")
    parser.add_argument("--require-shared-intx", action="store_true",
                        help="require shared disk and USB host INTx, or shared ACPI disk and virtio INTx")
    parser.add_argument("--cpus", type=int, default=1, help="requested and required online CPU count")
    debugger = parser.add_mutually_exclusive_group()
    debugger.add_argument("--gdb-port", type=int, help="optional GDB server on 127.0.0.1")
    debugger.add_argument("--gdb-pipe", action="store_true", help="optional GDB named pipes under the output directory")
    parser.add_argument("--gdb-wait", action="store_true", help="halt the CPU until a connected debugger continues it")
    probe = parser.add_mutually_exclusive_group()
    probe.add_argument("--yield-probe", action="store_true",
                       help="run the installed static port-yield-probe instead of the default uname/sleep test")
    probe.add_argument("--runtime-probe", action="store_true",
                       help="check the C, Rust and C++ probes installed by check-image.py --runtime-copy")
    parser.add_argument("--inhibit-test", action="store_true",
                        help="check driver suspend holds before --park-test (requires --irq-copy)")
    probe.add_argument("--park-test", action="store_true",
                       help="park and restart all secondary CPUs twice without suspending the system")
    parser.add_argument("--desktop-hotplug", action="store_true",
                        help="during --desktop-test unplug the keyboard with Shift held and attach another")
    probe.add_argument("--desktop-test", action="store_true",
                       help="log in to the desktop image and exercise USB HID through Orbital Terminal")
    probe.add_argument("--suspend-test", action="store_true",
                       help="run two PSCI SYSTEM_SUSPEND cycles and NVMe checks with the QEMU EL3 ROM")
    usb_modes = parser.add_mutually_exclusive_group()
    usb_modes.add_argument("--usb3-test", action="store_true",
                           help="with --suspend-test, check a keyboard and SuperSpeed disk on xHCI across wake")
    parser.add_argument("--usb3-poll", action="store_true",
                        help="with --usb3-test, disable interrupts at boot and require polling")
    usb_modes.add_argument("--usb2-test", action="store_true",
                        help="with --suspend-test, check OHCI keyboard LEDs and EHCI reads before and after wake")
    probe.add_argument("--freeze-test", action="store_true",
                       help="exercise timer and SPI wake from bounded light sleep")
    parser.add_argument("--wake-irq", action="store_true",
                        help="with --freeze-test, check direct wake and IRQ delivery using --qemu-copy")
    parser.add_argument("--nvme-limits", action="store_true",
                        help="limit the boot drive to 128 I/O queue entries and 128 KiB commands")
    probe.add_argument("--nvme-probe", choices=("error", "timeout", "mixed", "metadata"),
                       help="test isolation of failed or unsupported NVMe namespaces")
    probe.add_argument("--nvme-access", action="store_true",
                       help="check sizes and exclusive access on a standard NVMe root image")
    park_fault = parser.add_mutually_exclusive_group()
    park_fault.add_argument("--missed-ipi", action="store_true",
                            help="first expect a cancelled round on a test-only missed-park-ipi kernel")
    park_fault.add_argument("--delayed-off", action="store_true",
                            help="first expect recovery on a test-only delayed-cpu-off kernel")
    probe.add_argument("--package-test", action="store_true",
                       help="read the installed package inventory using the guest's pkg command")
    probe.add_argument("--displayport-test", action="store_true",
                       help="verify the installed transmitter firmware and the missing-board guard")
    probe.add_argument("--compiler-test", action="store_true",
                       help="build and run C, C++ and offline Rust/C programs on the full system")
    probe.add_argument("--fork-test", action="store_true",
                       help="check the fork grant snapshot across parent mapping changes on --qemu-copy")
    probe.add_argument("--input-test", action="store_true",
                       help="check producer removal using the --qemu-copy input probe")
    probe.add_argument("--irq-test", action="store_true",
                       help="inject high shared SPIs into a copy made with check-image.py --irq-copy")
    probe.add_argument("--slot-test", action="store_true",
                       help="check A/B boot and confirmation against board_image.py's manifest")
    probe.add_argument("--migration-test", action="store_true",
                       help="convert a private copy of a single-system board image and boot slot B")
    probe.add_argument("--install-test", type=Path, metavar="UPDATE.img",
                       help="install a separate fresh root on a private A/B copy and boot it")
    parser.add_argument("--stage-first", action="store_true",
                        help="use stage, verify and explicitly schedule the --install-test trial")
    parser.add_argument("--manual-confirm", action="store_true",
                        help="expect an unconfirmed diagnostic trial, then mark it good explicitly")
    parser.add_argument("--interrupt-copy", action="store_true",
                        help="interrupt --migration-test after the GPT change, then resume")
    scenario = parser.add_mutually_exclusive_group()
    scenario.add_argument("--slot-switch", action="store_true", help="switch slots in the boot menu")
    scenario.add_argument("--slot-rollback", action="store_true",
                          help="interrupt 1 to 3 trial boots on a private copy and check rollback")
    scenario.add_argument("--slot-readonly", action="store_true",
                          help="mark redox/slot read-only on a private copy and check fallback")
    parser.add_argument("--peer-image", type=Path, help="second independent A/B disk for --slot-test")
    args = parser.parse_args()
    if args.firmware is None:
        args.firmware = (ROOT / ".build/qemu-el3/flash.bin" if args.suspend_test else
                         ROOT / ".build/firmware-local/usr/share/edk2/aarch64/QEMU_EFI.silent.fd")
    if not args.image.is_file() or not args.firmware.is_file():
        parser.error("image and firmware must exist")
    if args.cpus < 1:
        parser.error("CPU count must be positive")
    if not 1 <= args.pci_slot <= 31:
        parser.error("--pci-slot must be between 1 and 31")
    if args.usb3_poll and (not args.usb3_test or args.require_shared_intx):
        parser.error("--usb3-poll requires --usb3-test without --require-shared-intx")
    if args.require_shared_intx and not (args.usb2_test or args.usb3_test):
        if args.acpi != "on" or not (args.virtio_gpu or args.virtio_net):
            parser.error("--require-shared-intx needs --usb2-test, --usb3-test or --acpi on with a virtio GPU or NIC")
    usb_test = args.usb2_test or args.usb3_test
    if usb_test and not args.suspend_test:
        parser.error("--usb2-test and --usb3-test require --suspend-test")
    if args.wake_irq and not args.freeze_test:
        parser.error("--wake-irq requires --freeze-test")
    if args.inhibit_test and not args.park_test:
        parser.error("--inhibit-test requires --park-test")
    if args.suspend_test:
        if args.acpi != "off" or args.gic_version != "3" or args.cpus < 2:
            parser.error("--suspend-test requires GICv3, ACPI off and at least two CPUs")
        args.nvme_access = True
    if args.park_test and args.cpus < 2:
        parser.error("--park-test needs at least two CPUs")
    if args.seconds is None:
        args.seconds = 900 if args.compiler_test else 200 if args.desktop_test or usb_test else 90
    if (args.missed_ipi or args.delayed_off) and not args.park_test:
        parser.error("CPU parking fault checks require --park-test")
    if args.desktop_hotplug and not args.desktop_test:
        parser.error("--desktop-hotplug requires --desktop-test")
    if args.desktop_test and args.virtio_gpu:
        parser.error("The desktop check uses the firmware framebuffer")
    if (args.peer_image or args.slot_switch or args.slot_rollback or args.slot_readonly) and not args.slot_test:
        parser.error("slot options need --slot-test")
    if args.interrupt_copy and not args.migration_test:
        parser.error("--interrupt-copy needs --migration-test")
    if args.stage_first and not args.install_test:
        parser.error("--stage-first needs --install-test")
    if args.manual_confirm and not (args.install_test or args.slot_test):
        parser.error("--manual-confirm needs --install-test or --slot-test")
    if (args.slot_rollback or args.migration_test or args.install_test) and (args.gdb_port or args.gdb_pipe):
        parser.error("Multi-boot checks run unattended and cannot use a debugger")
    if (args.slot_test or args.migration_test or args.install_test) and args.disk != "nvme":
        parser.error("Slot checks require NVMe")
    if (args.nvme_probe or args.nvme_limits or args.nvme_access) and args.disk != "nvme":
        parser.error("NVMe probes require --disk nvme")
    if args.gdb_port is not None and not 1 <= args.gdb_port <= 65535:
        parser.error("GDB port must be in 1..65535")
    if args.gdb_wait and args.gdb_port is None and not args.gdb_pipe:
        parser.error("--gdb-wait requires --gdb-port or --gdb-pipe")
    try:
        if args.migration_test or args.install_test:
            from slot_migration import change_and_boot
            return change_and_boot(args, boot)
        if usb_test:
            from usb_host_probe import usb_image
            with usb_image(args.image, args.output, args.usb3_poll) as image:
                return boot(args, usb_image=image)
        return boot(args)
    except (OSError, KeyError, ValueError, subprocess.CalledProcessError) as exc:
        parser.error(str(exc))


def boot(args, *, change=None, usb_image=None):
    args.output.mkdir(parents=True, exist_ok=True)
    image = change.image if change else (usb_image or args.image)
    if args.nvme_access:
        from persistent_image import partitions
        table = json.loads(subprocess.check_output(["sfdisk", "--json", image]))["partitiontable"]
        length = image.stat().st_size
        partitions(table, length)
        if [p.get("name") for p in table["partitions"]] != ["BIOS", "EFI", "REDOX"]:
            raise ValueError("--nvme-access expects BIOS, EFI and REDOX in that order")
        sizes = (length, table["partitions"][2]["size"] * table["sectorsize"])
        sibling_size = table["partitions"][0]["size"] * table["sectorsize"]
        device = f"/scheme/disk.pci-0000-00-{args.pci_slot:02x}.0-nvme/1".encode()
    drive = f"if=none,id=redox,file={str(image).replace(',', ',,')},format=raw"
    if not change:
        drive += ",snapshot=on"
    disk = "nvme,drive=redox,serial=PBP0001" if args.disk == "nvme" else "virtio-blk-pci,drive=redox"
    disk += f",addr=0x{args.pci_slot:x}"
    if args.nvme_limits:
        disk += ",mqes=127,mdts=5"
    if args.peer_image or args.install_test or args.nvme_probe or args.compiler_test:
        disk += ",bootindex=1"
    machine = f"virt,gic-version={args.gic_version},virtualization=on,acpi={args.acpi}"
    if args.suspend_test:
        machine += ",secure=on"
    command = [args.qemu, "-machine", machine,
               "-cpu", "cortex-a72", "-smp", str(args.cpus), "-m", "2048", "-bios", str(args.firmware),
               "-drive", drive,
               "-device", disk, "-device", "ramfb", "-display", "none",
               "-serial", "stdio", "-monitor", "none", "-nic", "none", "-no-reboot"]
    slots = {"blk": args.pci_slot} if args.disk == "virtio" else {}
    free = (slot for slot in range(1, 32) if slot != args.pci_slot)
    slot_probe = None
    if args.nvme_probe:
        bad_slot = next(free)
        good_disk = f"disk.pci-0000-00-{args.pci_slot:02x}.0-nvme"
        bad_disk = f"disk.pci-0000-00-{bad_slot:02x}.0-nvme"
        blank = {"driver": "null-co", "size": 8 << 20, "read-zeroes": True}
        if args.nvme_probe == "timeout":
            fault = {**blank, "latency-ns": 4_000_000_000}
        elif args.nvme_probe == "metadata":
            fault = blank.copy()
        else:
            fault = {"driver": "blkdebug", "image": blank,
                     "inject-error": [{"event": "none", "iotype": "read", "errno": 5,
                                       "sector": 0, "immediately": True}]}
        fault["node-name"] = "iofail"
        metadata = ",ms=8,mset=1" if args.nvme_probe == "metadata" else ""
        command += ["-blockdev", json.dumps(fault),
                    "-device", f"nvme,id=probe,serial=PBPFAIL,addr=0x{bad_slot:x}",
                    "-device", "nvme-ns,bus=probe,nsid=1,drive=iofail,bootindex=2" + metadata]
        if args.nvme_probe in ("mixed", "metadata"):
            size = ",logical_block_size=4096,physical_block_size=4096" if metadata else ""
            command += ["-blockdev", json.dumps({**blank, "node-name": "iopass"}),
                        "-device", "nvme-ns,bus=probe,nsid=2,drive=iopass,bootindex=3" + size]
    update_slot = None
    if args.install_test:
        update_slot = next(free)
        path = str(change.source).replace(",", ",,")
        command += ["-drive", f"if=none,id=update,file={path},format=raw,snapshot=on",
                    "-device", f"nvme,drive=update,serial=PBP0003,addr=0x{update_slot:x},bootindex=2"]
    if args.slot_test:
        from slot_probe import SlotProbe, metadata
        peer = peer_slot = None
        if args.peer_image:
            peer = metadata(args.peer_image)
            peer_slot = next(free)
            path = str(args.peer_image).replace(",", ",,")
            command += ["-drive", f"if=none,id=peer,file={path},format=raw,snapshot=on",
                        "-device", f"nvme,drive=peer,serial=PBP0002,addr=0x{peer_slot:x},bootindex=2"]
        slot_probe = SlotProbe(metadata(args.image), args.pci_slot, args.slot_switch,
                               peer, peer_slot, args.slot_rollback, args.slot_readonly,
                               manual=args.manual_confirm)
    if args.virtio_gpu:
        slots["gpu"] = next(free)
        command += ["-device", f"virtio-gpu-pci,addr=0x{slots['gpu']:x}"]
    if args.virtio_net:
        slots["net"] = next(free)
        command += ["-netdev", "user,id=net0,restrict=on,ipv6=off",
                    "-device", f"virtio-net-pci,netdev=net0,romfile=,addr=0x{slots['net']:x}"]
    if args.gdb_port is not None:
        command += ["-gdb", f"tcp:127.0.0.1:{args.gdb_port}"]
    if args.gdb_pipe:
        base = args.output.resolve() / "gdb"
        for suffix in (".in", ".out"):
            pipe = Path(str(base) + suffix)
            if not pipe.exists():
                os.mkfifo(pipe, 0o600)
            elif not stat.S_ISFIFO(pipe.stat().st_mode):
                raise ValueError(f"GDB pipe path is not a FIFO: {pipe}")
        command += ["-chardev", f"pipe,id=gdb,path={base}", "-gdb", "chardev:gdb"]
    if args.gdb_wait:
        command += ["-S"]
    data = bytearray()
    clean = b""
    stage = "firmware"
    entered = False
    password_time = None
    command_time = None
    queries = 0
    success = False
    irq = None
    irq_error = None
    desktop = None
    desktop_error = None
    usb = None
    usb_error = None
    toolchain_sha256 = None
    started = time.monotonic()
    ansi = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")
    with (args.output / "qemu.log").open("wb") as stderr, \
            (args.output / "serial.log").open("wb") as serial, ExitStack() as channels:
        environment = os.environ.copy()
        environment["TMPDIR"] = str(args.output.resolve())
        if args.compiler_test:
            # Feed the unmodified script over a second disk. Sending the full
            # source as an interactive command can overflow the serial input.
            script = (ROOT / "tests/guest-toolchain.sh").read_bytes()
            toolchain_sha256 = hashlib.sha256(script).hexdigest()
            content, blocks = toolchain_media(script)
            scratch = channels.enter_context(tempfile.TemporaryDirectory(dir=args.output))
            media = Path(scratch) / "toolchain.img"
            with media.open("wb") as f:
                f.write(content)
                f.truncate(max(len(content), 1 << 20))
            slot = next(free)
            source = f"/scheme/disk.pci-0000-00-{slot:02x}.0-nvme/1"
            path = str(media).replace(",", ",,")
            command += ["-drive", f"if=none,id=tools,file={path},format=raw,snapshot=on",
                        "-device", f"nvme,drive=tools,serial=PBPTOOLS,addr=0x{slot:x},bootindex=2"]
            toolchain = f"dd if={source} bs=4096 count={blocks} | bash && ".encode()
        if args.slot_rollback or args.slot_readonly:
            scratch = channels.enter_context(tempfile.TemporaryDirectory(dir=args.output))
            command = slot_probe.prepare_copy(args, command, environment, Path(scratch))
            started = time.monotonic()
        if change and args.interrupt_copy:
            change.interrupt(args, command, environment)
            started = time.monotonic()
        fds = ()
        if args.desktop_test or args.usb2_test or args.usb3_test:
            parent, child = (channels.enter_context(s) for s in socket.socketpair())
            parent.settimeout(5)
            stream = channels.enter_context(parent.makefile("rwb"))
            fds = (child.fileno(),)
            command += ["-chardev", f"socket,id=qmp,fd={fds[0]}", "-mon", "chardev=qmp,mode=control"]
            if args.desktop_test:
                import orbital_probe
                desktop = orbital_probe.DesktopProbe(stream, args.output, hotplug=args.desktop_hotplug)
                command += ["-device", f"qemu-xhci,id=xhc,addr=0x{next(free):x}",
                            "-device", "usb-kbd,bus=xhc.0,id=kbd,port=1", "-device", "usb-mouse,bus=xhc.0,port=2"]
            else:
                from usb_host_probe import UsbHosts
                usb_slots = (next(free),) if args.usb3_test else (next(free), next(free))
                usb = UsbHosts(stream, usb_slots, SUSPEND_CYCLES, *suspend_steps(device),
                               polling=args.usb3_poll)
                command += usb.devices(channels, args.output)
        if args.irq_test or args.freeze_test:
            parent, child = (channels.enter_context(s) for s in socket.socketpair())
            parent.settimeout(5)
            probe = FreezeProbe if args.freeze_test else IrqProbe
            if args.wake_irq:
                probe = OwnedWakeProbe
            irq = probe(channels.enter_context(parent.makefile("rwb")), args.gic_version, args.cpus)
            fds = (child.fileno(),)
            command += ["-chardev", f"socket,id=qt,fd={fds[0]}", "-qtest", "chardev:qt"]
        process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr,
                                   env=environment, pass_fds=fds)
        if fds:
            child.close()
        selector = selectors.DefaultSelector()
        selector.register(process.stdout, selectors.EVENT_READ)

        def send(value):
            process.stdin.write(value)
            process.stdin.flush()

        try:
            while process.poll() is None and time.monotonic() - started < args.seconds:
                ready = (password_time is not None and command_time is None
                         and time.monotonic() - password_time >= 1)
                if ready and usb:
                    stage = "usb-hosts"
                    try:
                        ready = usb.service(clean, send)
                    except (OSError, ValueError) as exc:
                        usb_error = str(exc)
                        break
                if ready and desktop:
                    stage = "orbital"
                    try:
                        desktop.service(clean)
                    except (OSError, ValueError) as exc:
                        desktop_error = str(exc)
                        break
                    ready = desktop.done
                if ready:
                    # ACPI sets up the interrupt controller before the SPCR
                    # console. Recover those messages from the kernel log.
                    early = b"cat /scheme/sys/log && " if args.acpi == "on" else b""
                    if args.yield_probe:
                        send(early + b"/usr/bin/port-yield-probe\r")
                    else:
                        prefix = (b"port-check-static > /dev/null && port-check-dynamic > /dev/null "
                                  b"&& port-check-unwind && port-check-cxx && " if args.runtime_probe else b"")
                        if desktop:
                            prefix = desktop.verification_command()
                        if args.park_test:
                            # A buffered printf retries its data at exit on
                            # EBUSY. cat uses an unbuffered writer on Redox.
                            write = b"printf park-test | cat > /scheme/sys/suspend"
                            prefix = ((write + b" && ") * PARK_CYCLES
                                      + b"printf '%s_%s\\n' PBP RESUMES && cat /scheme/sys/resume_count && ")
                            if args.missed_ipi or args.delayed_off:
                                prefix = (write + b" || printf '%s_%s\\n' PBP CANCELLED && " + prefix)
                            if args.inhibit_test:
                                prefix = b"port-check-inhibit --qemu && " + prefix
                        if args.fork_test:
                            prefix = b"port-check-fork --qemu && "
                        if args.input_test:
                            prefix = b"port-check-input --qemu && "
                        if args.package_test:
                            prefix = (b"printf '%s_%s\\n' PBP PACKAGES && pkg --yes list && "
                                      b"printf '%s_%s\\n' PBP PACKAGES_END && ")
                        if args.displayport_test:
                            driver = b"/usr/lib/drivers/rk3399-dpd"
                            prefix = (driver + b" --check-firmware && " + driver
                                      + b" --probe || printf '%s_%s\\n' PBP NO_DPTX && ")
                        if args.compiler_test:
                            prefix = toolchain
                        if args.nvme_access:
                            prefix = nvme_access_command(device, sibling_size)
                            if args.suspend_test and not usb:
                                prefix = suspend_command(device) + prefix
                        if args.nvme_probe:
                            prefix = (b"printf '%s_%s\\n' PBP DISKS && ls -1 /scheme && "
                                      b"printf '%s_%s\\n' PBP DISKS_END && ")
                            if args.nvme_probe in ("mixed", "metadata"):
                                path = b"/scheme/" + bad_disk.encode()
                                prefix += (b"test -e " + path + b"/1 || printf '%s_%s\\n' PBP NS_MISSING && "
                                           b"dd if=" + path + b"/2 bs=4096 count=1 of=/dev/null && "
                                           b"printf '%s_%s\\n' PBP NS_OK && ")
                        if args.irq_test:
                            prefix = f"port-check-irq --qemu-v{args.gic_version} && ".encode()
                        if args.freeze_test:
                            controls = (b"test -f /scheme/sys/freeze && test -f /scheme/sys/suspend && "
                                        b"test -f /scheme/sys/trial_ok && test -s /scheme/sys/resume_count && ")
                            timer = b"printf 'timeout=1' | cat > /scheme/sys/freeze && "
                            early_wake = b"printf 'timeout=5 wake-spi=287' | cat > /scheme/sys/freeze && "
                            if args.wake_irq:
                                early_wake = b"port-check-irq --qemu-freeze && "
                            prefix = (controls + timer + early_wake + timer
                                      + b"printf '%s_%s\\n' PBP RESUMES && cat /scheme/sys/resume_count && ")
                        if slot_probe:
                            prefix = slot_probe.command()
                        if change:
                            prefix = change.command(update_slot)
                        shell = b"uname -a && sleep 2 && printf '%s_%s\\n' PBP SHELL_OK"
                        if args.compiler_test:
                            shell += b" || printf '%s_%s\\n' PBP TOOLS_FAILED"
                        send(early + prefix + shell + b"\r")
                    command_time = time.monotonic()
                    stage = "shell-command"
                if not selector.select(0.02 if stage in ("orbital", "usb-hosts") else 0.2):
                    continue
                chunk = os.read(process.stdout.fileno(), 65536)
                if not chunk:
                    break
                serial.write(chunk)
                serial.flush()
                data.extend(chunk)
                # Answer the terminal cursor-position query over the same
                # serial stream; no graphical display or external socket.
                total_queries = data.count(b"\x1b[6n")
                for _ in range(total_queries - queries):
                    send(b"\x1b[24;1R")
                queries = total_queries
                clean = ansi.sub(b"", data).replace(b"\r", b"")
                if args.fork_test and (b"panicked at " in clean or b"NAME /usr/bin/port-check-fork" in clean):
                    break
                if args.input_test and (b"panicked at " in clean or b"NAME /usr/bin/port-check-input" in clean):
                    break
                if args.compiler_test and b"\nPBP_TOOLS_FAILED\n" in clean:
                    break
                if irq is not None and command_time is not None:
                    try:
                        irq.service(clean, send)
                    except (ValueError, OSError) as err:
                        irq_error = str(err)
                        break
                    if b"panicked at " in clean or b"NAME /usr/bin/port-check-irq" in clean:
                        break
                if not entered and b"Press e to edit boot environment" in clean:
                    send(b"s\r" if args.slot_switch else b"\r")
                    entered = True
                    stage = "kernel-boot"
                if stage == "kernel-boot" and b"redox login:" in clean:
                    send(b"root\r")
                    stage = "login"
                    print("Redox login prompt reached", flush=True)
                if stage == "login" and re.search(rb"[Pp]assword:", clean):
                    send(b"password\r")
                    stage = "password-sent"
                    password_time = time.monotonic()
                if args.yield_probe and b"NAME /usr/bin/port-yield-probe" in clean:
                    # The static probe deliberately traps after checking the
                    # real kernel ABI. Its BRK immediate identifies success;
                    # earlier driver exceptions must not satisfy this check.
                    last_fault = clean[clean.rfind(b"ESR_EL1:"):]
                    success = bool(re.search(rb"ESR_EL1:\s+00000000F200600D\b", last_fault))
                    stage = "yield-probe"
                    break
                if not args.yield_probe and b"\nPBP_SHELL_OK\n" in clean and command_time is not None:
                    success = (time.monotonic() - command_time >= 2 and
                               (not args.runtime_probe or
                                (b"\nPBP_UNWIND_OK\n" in clean and b"\nPBP_CXX_OK\n" in clean)))
                    break
                if b"KERNEL PANIC" in clean and b"\nHALT" in clean:
                    break
                if re.search(rb"UNHANDLED EXCEPTION[^\n]*NAME /usr/bin/(?:uname|sleep)[^\n]*\n", clean):
                    break
        finally:
            process.terminate()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
            selector.close()
    limitations = boot_failures(data, args.yield_probe)
    if desktop:
        if desktop_error:
            limitations.append(desktop_error)
        limitations.extend(orbital_probe.failures(clean, desktop.directory))
    if usb and not usb.verified(clean):
        limitations.append(usb_error or f"USB check stopped in generation {usb.generation} at {usb.phase}.")
    limitations.extend(virtio_failures(clean, slots))
    disk_gsi = acpi_disk_gsi(clean, args.pci_slot)
    peers = shared_peers(clean, args.pci_slot, slots)
    usb_irq = usb.shared_irq(clean) if usb else None
    if args.require_shared_intx:
        if usb and usb_irq is None:
            limitations.append("NVMe and the USB hosts did not open the same GIC interrupt.")
        elif not usb and not peers:
            limitations.append("No other active PCI device shares the disk's ACPI interrupt.")
    if args.acpi == "on":
        if b"using ACPI backend" not in clean or disk_gsi is None:
            limitations.append("Missing ACPI PCI interrupt route for the disk.")
    elif b"using devicetree backend" not in clean:
        limitations.append("Missing device-tree hardware discovery.")
    if args.fork_test and clean.count(b"\nPBP_FORK_OK\n") != 1:
        limitations.append("Missing fork snapshot and live mapping checks.")
    if args.input_test and not input_verified(clean):
        limitations.append("Missing ordered input producer close and shared keyboard checks.")
    if args.inhibit_test and (clean.count(b"\nPBP_INHIBIT_OK\n") != 1
                              or clean.find(b"PBP_INHIBIT_OK") > clean.find(b"suspend: park-test:")):
        limitations.append("Missing driver suspend inhibition before CPU parking.")
    suspended = suspend_times(clean, args.cpus) if args.suspend_test else None
    if args.suspend_test and not nvme_resume_verified(clean):
        limitations.append("Missing re-created NVMe queues, identity check or new transfer after resume.")
    if args.suspend_test and suspended is None:
        limitations.append("Missing ordered TF-A suspend, CPU restart, resume count or disk evidence.")
    if args.park_test and not park_verified(clean, args.cpus, args.missed_ipi, args.delayed_off):
        limitations.append("Incomplete CPU parking or an unexpected system suspend.")
    if args.nvme_probe and not nvme_error_verified(clean, good_disk, bad_disk, args.nvme_probe):
        limitations.append("Missing NVMe probe evidence or unexpected disk publication.")
    if args.nvme_access and not nvme_access_verified(clean, device, sizes):
        limitations.append("Incorrect NVMe sizes, locks or sibling partition access.")
    if args.nvme_limits and (b"Max transfer per command: 128 KiB (MDTS 5)" not in clean
                             or b"nvmed: I/O queue entries SQ=64 CQ=128" not in clean):
        limitations.append("Missing NVMe transfer or queue limits.")
    if irq is not None and not irq.verified(clean):
        detail = f"IRQ probe reached {irq.index} of {len(irq.steps)} steps."
        if args.freeze_test:
            waits = [int(row[2]) for row in FreezeProbe.measurements(clean)]
            detail += f" Check wake order, IRQ delivery, CPU restarts and WFI counts {waits}."
        limitations.append(irq_error or detail)
    packages = package_inventory(clean) if args.package_test else None
    if args.package_test and packages is None:
        limitations.append("Missing or incomplete guest package inventory.")
    if args.displayport_test and not displayport_verified(clean):
        limitations.append("Expected verified firmware and rejection at the missing power lease on QEMU.")
    if args.compiler_test and not toolchain_verified(clean):
        limitations.append("Missing or out-of-order C, C++ or Cargo build and execution evidence.")
    slot_result = None
    if slot_probe:
        try:
            slot_result = slot_probe.verify(clean)
        except ValueError as exc:
            limitations.append(str(exc))
    if limitations:
        success = False
    if b"MSI-X is not implemented on this architecture" in data:
        limitations.append("PCI virtio-blk aborted on its unsupported AArch64 MSI-X path.")
    if b"NAME /usr/bin/uname" in data:
        limitations.append("uname aborted; the shell/timer test is incomplete.")
        success = False
    if b"NAME /usr/bin/sleep" in data:
        limitations.append("sleep faulted; timed userspace wakeup remains unverified.")
        success = False
    gic_initialized = b"GICv3: 288 IRQs" in data
    timer_initialized = b"architected timer virq = 27 (virtual)" in data
    cpu_report = re.search(rb"BSP: ([0-9]+) CPUs", data)
    online_cpus = int(cpu_report[1]) if cpu_report else None
    ap_self_tests = sorted(set(int(match[1]) for match in re.finditer(
        rb"CPU logical #?([0-9]+): local SGI/timer self-test passed", data)))
    success = (success and timer_initialized and (args.gic_version != "3" or gic_initialized)
               and online_cpus == args.cpus and ap_self_tests == list(range(1, args.cpus)))
    report = {
        "time_utc": datetime.now(timezone.utc).isoformat(),
        "platform": f"QEMU virt, GICv{args.gic_version}, ACPI {args.acpi}, Cortex-A72, {args.cpus} CPUs, UEFI EL2 to EL1",
        "disk": args.disk,
        "pci_slot": args.pci_slot,
        "virtio_slots": slots,
        "acpi_disk_gsi": disk_gsi,
        "acpi_disk_irq_peers": peers,
        "shared_usb_nvme_irq": usb_irq,
        "requested_cpus": args.cpus,
        "online_cpus": online_cpus,
        "ap_sgi_timer_self_tests": ap_self_tests,
        "status": "passed" if success else "failed",
        "test": ("static userspace yield/register probe" if args.yield_probe else
                 "fork grant enumeration during concurrent mapping changes" if args.fork_test else
                 "input scheme key and button release on last producer close" if args.input_test else
                 "shared high interrupt delivery and mask checks" if args.irq_test else
                 "USB keyboard and mouse, graphical login and Orbital Terminal" if desktop else
                 "timer, SPI 287 and repeated timer wake from light sleep" if args.freeze_test else
                 "TF-A suspend with xHCI keyboard, SuperSpeed disk and mounted NVMe root" if args.usb3_test else
                 "TF-A suspend with OHCI keyboard, EHCI disk and mounted NVMe root" if usb else
                 "TF-A PSCI system suspend, CPU restart and mounted NVMe access" if args.suspend_test else
                 "mounted NVMe disk sizes and exclusive access" if args.nvme_access else
                 "secondary NVMe namespace checks and healthy root isolation" if args.nvme_probe else
                 "two CPU park/restart cycles, resume count, uname and timed sleep" if args.park_test else
                 "installed package list, uname and timed sleep" if args.package_test else
                 "transmitter firmware and rejection on a non-RK3399 guest" if args.displayport_test else
                 "native C, C++ exceptions, offline Cargo with C library" if args.compiler_test else
                 "A/B disk selection, slot status, uname and timed sleep" if args.slot_test else
                 f"slot {change.label} and scheduling the trial" if change else
                 "static and dynamic headers, unwinding, uname and timed sleep" if args.runtime_probe else
                 "uname and timed sleep"),
        "last_stage": stage,
        "elapsed_seconds": round(time.monotonic() - started, 2),
        "serial_login_and_sleep_verified": success and not args.yield_probe,
        "userspace_yield_probe_verified": success and args.yield_probe,
        "runtime_probe_verified": success and args.runtime_probe,
        "displayport_guard_verified": success and args.displayport_test,
        "compiler_probe_verified": success and args.compiler_test,
        "compiler_script_sha256": toolchain_sha256,
        "shared_irqs_verified": list(irq.IDS) if success and args.irq_test else [],
        "freeze_wake_verified": ["timer", "SPI 287", "timer"] if success and args.freeze_test else [],
        "wake_irq_delivery_verified": bool(success and args.wake_irq),
        "freeze_waits": ([int(row[2]) for row in FreezeProbe.measurements(clean)]
                         if args.freeze_test else []),
        "nvme_probe_verified": args.nvme_probe if success else None,
        "nvme_access_verified": success and args.nvme_access,
        "nvme_limits_verified": success and args.nvme_limits,
        "installed_packages": packages,
        "fork_verified": success and args.fork_test,
        "input_verified": success and args.input_test,
        "desktop_verified": success and args.desktop_test,
        "desktop_hotplug_verified": success and args.desktop_hotplug,
        "usb2_resume_verified": success and args.usb2_test,
        "usb3_resume_verified": success and args.usb3_test,
        "usb3_interrupts_verified": success and args.usb3_test and not args.usb3_poll,
        "usb3_polling_verified": success and args.usb3_poll,
        "verified_slots": slot_result,
        "suspend_inhibition_verified": bool(success and args.inhibit_test),
        "system_suspend_ms": suspended if success else None,
        "nvme_resume_verified": success and args.suspend_test,
        "firmware_sha256": hashlib.sha256(args.firmware.read_bytes()).hexdigest(),
        "cpu_park_cycles_verified": PARK_CYCLES if success and args.park_test else 0,
        "missed_park_ipi_verified": success and args.missed_ipi,
        "late_cpu_off_verified": success and args.delayed_off,
        "gicv3_initialized": gic_initialized,
        "virtual_timer_initialized": timer_initialized,
        "limitations": limitations,
        "image_sha256": hashlib.file_digest(args.image.open("rb"), "sha256").hexdigest(),
        "usb_boot_image_sha256": hashlib.file_digest(usb_image.open("rb"), "sha256").hexdigest()
                                  if usb_image else None,
        "command": command,
    }
    (args.output / "result.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))
    if not success:
        print(data.decode("utf-8", errors="replace")[-6000:])
    return 0 if success else 1


if __name__ == "__main__":
    raise SystemExit(main())
