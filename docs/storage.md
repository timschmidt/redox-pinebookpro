# NVMe bring-up

The Pinebook Pro boots Redox from the SD card or eMMC. After switching
to the persistent root, `40_pcie-rk3399` starts `pcid` for the RK3399
root complex. The disk driver is a separate process. On this board the
SSD normally appears at `/scheme/disk.pci-0000-01-00.0-nvme/1`. The
number after the last slash is the NVMe namespace ID.

The Intel Optane M10 in the test machine has answered intermittently.
Look for a trained link, a valid PCI vendor ID, a controller model,
namespace geometry and a successful first read, in that order. An
earlier boot with a visible disk does not establish that the next one
will complete. Avoid writing to the drive while diagnosing it.

## What a failed probe does

* The driver allows five seconds for namespace and I/O queue setup,
  then three seconds for the first block of **each** namespace. Only a
  complete read qualifies it for partition scanning. A completed read
  error excludes that namespace and leaves readable siblings available
  with their original numbers.
* An unanswered command leaves the entire controller offline. The
  driver signals readiness to the PCI spawner so that other drives can
  start. It retains the queue memory, 2 MiB buffer and interrupt handler
  until reboot. A late DMA completion can still use those pages.
* On a writable root, `/var/lib/pcid/<disk-scheme>-probe` records
  `probing`, then `failed` or `ok`. If a reset left `probing` behind,
  the next boot records `skipped` and lets the following boot try again.
  The marker cannot cover read-only initfs startup. A controller that
  has already stopped responding to a CPU register load can stall the
  RK3399 before any software deadline can run.
* These timeouts cover initial discovery. A later failure during a
  partition scan or normal I/O still needs controller recovery.

## Reproduce the failure on AArch64

Use an unmodified image with its default login and QEMU with the
`nvme-ns`, `null-co` and `blkdebug` devices. The runner boots a temporary
overlay on a working NVMe controller. All failures affect a separate
in-memory controller. No physical disk is used.

```sh
test_nvme_probe() {
    python3 scripts/test-redox-qemu.py --cpus 6 --seconds 180 \
        --firmware /usr/share/edk2/aarch64/QEMU_EFI.silent.fd \
        --image redox/build/aarch64/minimal/harddrive.img \
        --output ".build/nvme-$1-$2" --nvme-probe "$1" --pci-slot "$2" \
        --acpi "$3"
}
test_nvme_probe error 1 off
test_nvme_probe error 2 on
test_nvme_probe mixed 1 off
test_nvme_probe timeout 2 off
```

The second command makes the failing controller start first. For
`error`, QEMU reports an I/O error on reads of sector zero. Before the
fix, the partition scan repeated the failing read and Redox published
the disk anyway. The runner checks for one failed command, a missing
disk scheme and an independent healthy root. With `mixed`, it also
checks that namespace 1 is absent and namespace 2 is accessible on the
same controller. For `timeout`, the backing device takes four seconds
per read. This also slows down UEFI. The shell must remain usable after
the late completion. See `serial.log` and `result.json` in each output
directory. These tests exercise the generic driver. The RK3399 link,
PHY, power supply and Optane hardware require the
[attended checks](board-checks.md#one-attended-session).
