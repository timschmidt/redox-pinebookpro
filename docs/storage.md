# Storage bring-up

## SD card insertion

The DesignWare host identifies the card and reads sector zero before
trying DMA. With IDMAC it compares a 128 KiB programmed I/O read at
the end of the card with a DMA read of the same blocks. It fills the
bounce buffer with the inverse of the expected data first. A reported
completion with no transfer must fail even on zero-filled media.
A discrepancy leaves the card on programmed I/O.

Earlier builds wrote back the original bytes to test DMA writes.
Those blocks can hold the secondary GPT and user data. Current code
issues no block writes on insertion. The host simulation in
[`tests/dwmmc.rs`](../sources/base/drivers/storage/rk3399-mmcd/tests/dwmmc.rs) runs the production
initialisation code and checks the commands, including a false
completion. Run it with `scripts/test-bringup.sh`.

Both MMC hosts check the complete address range of the card before
publishing a disk. Commands have 32-bit arguments, so 512-byte sector
addressing can cover 2 TiB and byte addressing can cover 4 GiB.
The last block of each multiblock command must fit too. The SD driver
does not negotiate the [SDUC address extension](https://www.sdcard.org/cms/wp-content/themes/sdcard-org/dl.php?f=Part1_Physical_Layer_Simplified_Specification_Ver7.10.pdf#page=194)
(CMD22). A larger geometry is rejected at identification.

## Partition bounds

The block drivers use `partitionlib` before opening any partition.
A GPT entry must fit the usable range on the current device. The
reader supports the 128-byte entry layout decoded by its pinned
`gpt` library. It rejects a broken table as a whole so a later
partition cannot silently acquire another number. A protective MBR
alone never becomes a data volume. For an ordinary MBR, every partition
must fit in the number of complete logical sectors on the device.

To exercise the shared reader and partition I/O after source setup,
run `cargo test --locked -p partitionlib -p driver-block` in `base/`.
The fixtures include GPT and MBR images, truncated copies, a failed
array checksum, adjacent partitions and 4 KiB logical sectors.

## MMC recovery after deep sleep

On a new kernel resume count the eMMC driver resets the host, powers
the PHY back up and repeats card identification and bus negotiation
before I/O. If that fails it returns `EIO` and retries initialization
on the next request. The original capacity remains visible to the disk
scheme. A different CID, capacity or addressing mode returns `ENODEV`.
Even a retry of a single transfer checks for an intervening resume.
The driver also checks for a second suspend during initialization.

On the removable SD slot the first I/O after resume also restores
the RK3399 card clock and phases and runs the controller's read-only
initialization again. A different CID, size or addressing mode
prevents the original request and any retries from reaching the new
card. The following slot poll removes the old disk from the scheme,
invalidates handles, and restarts normal card detection and partition
discovery. Old open files do not migrate to the new medium. A CID
does not detect a cloned card with identical identification fields.

The current drivers hold a [kernel suspend inhibitor](light-sleep.md#driver-suspend-inhibitors)
across controller setup, card insertion and removal, and each disk
request. A transfer takes the hold before reading the resume count.
Initialization, DMA, retries and interrupt completion all finish before
the hold is released. An overlapping suspend request returns `EBUSY`.
A failed hold stops I/O. Older kernels without the control retain
generation checks but cannot exclude suspend while DMA is active.

Host tests cover recovery failure, replacement and the scope of the
hold. Earlier eMMC hardware tests used the size-only check. Other
devices may still be active. Keep storage idle for the
[attended suspend test](board-checks.md#one-attended-session).

## SPI1 boot flash

The Pinebook Pro routes SPI1 CS0 to the soldered GD25Q128. The boot
ROM checks this flash before eMMC. Inspect it with
`cat /scheme/spinor/info` or `rk3399-spinord --probe`. The latter
uses the active scheme if it exists. Without the scheme it initializes
the controller and reads status and identity. Neither path programs flash.
Use a single driver instance.

The `flash` file exports at most 16 MiB with three-byte addresses.
A root write must fit entirely in that window. A request holds
`/scheme/sys/suspend_inhibit` across read, merge, any necessary 4 KiB
erase, 256-byte page programs and readback. A kernel with a resume
counter but no inhibitor can still serve reads. A changed resume count
or a previous transfer error causes the next access to restore the
clock, pins and controller and recheck the three JEDEC bytes. This
identifies the part type and capacity. Identical parts share the same ID.

A failed request can have changed the flash. For example, a page
program may complete despite a controller timeout. The driver polls
the busy bit and issues Write Disable if the write enable latch
remains set. It reports the error without replaying the command.
If even the status read fails, it retains the hold through the
operation timeout. Read back the affected sectors against a known
good copy before deciding how to recover. The driver cannot guarantee
atomicity across power loss.

`scripts/test-bringup.sh --quiet` exercises the production byte loop
and sector updater using a loopback FIFO and simulated NOR. This
checks timeouts, stale FIFO state, partial commands, erasing across
a sector boundary, changed identity and failed readback without a board.
For command and status semantics see the
[GD25Q128C data sheet](https://www.tme.eu/Document/b992068fc8881a955b88cc005a910ccb/gd25q128c.pdf)
and the SPI_ENR and SPI_BAUDR definitions in the RK3399 TRM.

## NVMe bring-up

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

## Inspecting a mounted disk

On the first [desktop trial](board-checks.md#desktop-trial-on-emmc),
`lsblk` showed a question mark for the whole namespace. The partition
reported 14,402,191,360 bytes. The ring disk driver now handles `O_STAT`
separately. It can report both sizes while a filesystem owns a partition.
Root can check the next boot without reading raw sectors.

```sh
lsblk
stat -c '%s' /scheme/disk.pci-0000-01-00.0-nvme/1 /scheme/disk.pci-0000-01-00.0-nvme/1p0
```

A regular open still needs exclusive access. RedoxFS hands the open
disk to the ring's fixed file table and closes the original descriptor.
The lock lasts through the registration and pending requests. This
excludes the whole disk and the mounted partition and leaves other
partitions available. Metadata descriptors cannot issue I/O.

Run the following on the host with the standard BIOS, EFI and REDOX
partition layout. The probe compares the guest's sizes to the host
image length and `sfdisk --json`. It requires both conflicting reads
to fail with `ENOLCK` and one sector of the BIOS partition to be
readable. Requesting two bytes from its last byte must return a
single byte and then EOF. It uses QEMU's disposable overlay.

```sh
work=.build/reproduction
scripts/test-redox-qemu.py --image "$work/redox/build/aarch64/minimal/harddrive.img" \
    --cpus 6 --nvme-access --nvme-limits --seconds 150 --output "$work/nvme-access"
```

## RK3399 link and address assignment

Before mapping registers, `pcid` reads the named AXI and APB windows
at `0xf8000000` and `0xfd000000` and checks the outbound memory range.
Both the pinned Linux tree and the [U-Boot FIT](firmware.md) select
GPIO2_D4 for reset, four Gen1 lanes, no L0s and a 1000 ms scan delay.
The GPIO bank comes from the phandle in each tree. The legacy interrupt
is level-high SPI 50. Its fourth GICv3 cell must be zero to fit the
three-cell PCI driver interface.

Run `PBP_BOARD_DTB=/path/to/rk3399-pinebook-pro.dtb scripts/test-dtb.sh`
for each tree to check these values. The synthetic tests also exercise
reordered registers, reset polarity and invalid mappings without MMIO.

The host bridge only forwards configuration requests to bus 1, device
0. Its link must be up in L0 at each request, including both writes and
readbacks while sizing a 64-bit BAR. The endpoint's vendor register is
the only register read during Configuration Request Retry Status.
The driver maps memory BARs into `0xfa000000..0xfbe00000` with decoding
and bus mastering disabled. It checks the assignments and retains the
sizes for the PCI scan. Only the driver claiming a function enables
decoding. There is no port I/O window.

On a writable root, `/var/lib/pcid/rk3399-probe` stays at `probing`
until the generic PCI scan has found every assigned function with its
original device ID. A detected link loss during that scan, invalid BAR
or bad readback leaves the endpoint offline and records `failed`.
A stalled CPU can leave the marker at `probing`. The next boot skips
the endpoint once. A link check cannot prevent loss **after** a
transaction has started.

Run `scripts/test-bringup.sh endpoint` for a simulated link loss at
every step of configuration and invalid BAR cases. See the
[pci_types series](../upstream/external/pci_types/) for the separate
generic capability walk and memory sizing fixes.

## PCIe after deep sleep

The RK3399 root controller holds a suspend inhibitor through initial
enumeration and each later configuration access. On the first request
after a changed resume count it repeats the clock, reset, PHY, link
and bridge setup. All functions must return with the original PCI ID,
class and revision, subsystem, interrupt pin, and BAR assignments.
Only functions with a live driver channel regain memory decoding and
bus mastering. The board uses INTx. A failure leaves this controller
offline until restart. No driver can infer that an old MMIO mapping is
usable just because its virtual address remains mapped.

Host tests in `pcid/src/cfg_access/rockchip/endpoint.rs` simulate
changed devices, unclaimed functions, lost links and ignored writes.
Only physical deep sleep can verify the PHY and the link returning.

## NVMe after deep sleep

The disk driver holds a suspend inhibitor through command completion,
including transfers that use the caller's memory. A pending interrupt
can arrive before the first disk request on wake. The executor checks
the generation before inspecting completions or touching registers.

The first request after a change in `resume_count` goes through
`pcid` before any controller access. The driver checks the PCI ID,
class, revision, memory decoding, bus mastering, BAR type and address
and controller capabilities. It reads both halves of a 64-bit BAR
without writing to the register or repeating the size probe. It waits
for the controller to stop before replacing the old queues. It then
repeats Identify and compares the controller, firmware, namespace IDs,
identifiers, sizes and block formats with the boot records. Requests
wait for this check. A mismatch or failed reset leaves the disk offline
until restart. This recovery path supports legacy INTx only.

Identify and I/O queue setup have a five-second deadline after reset.
If the timer wins, the driver keeps the pending command's DMA storage
alive until exit. An ordinary I/O request still depends on the device
completing it. These checks cannot recover a stalled MMIO transaction.

The [firmware test](light-sleep.md#firmware-suspend-in-qemu) uses
a mounted NVMe root and requires two successive controller restores
and sector reads. Run the [board checks](board-checks.md#one-attended-session)
separately to exercise RK3399 link training and the physical drive.

## A disk sharing its interrupt

A shared INTx line stays masked until every registered handler has
acknowledged it. This can stall the root disk when a peer starts a
class driver. The peer needs to read its executable, while NVMe
needs the peer to acknowledge the line to deliver the next completion.

The queue executor now arms one monotonic timer while commands are
in flight on INTx. After 10 ms it rechecks the hardware completion
queue. Only real completions retire requests. A recheck cannot return
unfinished DMA memory or acknowledge the interrupt for a peer. A timer
already armed may fire once after the queue empties. No timer is
rearmed while idle. MSI and MSI-X do not use this fallback.

To reproduce, add `--pci-slot 5 --require-shared-intx` to the
[USB host test](light-sleep.md#usb-input-and-storage-over-two-firmware-cycles).
The disk in slot 5 uses pin A. OHCI in slot 1 uses A and EHCI in slot
2 uses D. On QEMU virt all three routed to interrupt 36. Two boots
stalled at the HID driver launch for 92 and 230 seconds before the
change. Replacing just the NVMe driver in the initfs allowed boot,
two firmware suspend cycles and the USB and NVMe I/O checks to finish
in 32.05 seconds. A second run with normal NVMe queue sizes took
37.65 seconds. The first timer-assisted completion is logged if one
occurs. Its timing depends on the host load.

The test checks the routes that each driver actually opened. All three
must report the same interrupt controller, SPI and level-high trigger.
A missing or repeated report fails the check. The 33.22 s run with
restricted queue sizes and the 34.00 s run with normal queues recorded
`shared_usb_nvme_irq` equal to 36. As a control, slot 1 for NVMe and
slots 2 and 3 for USB gave separate interrupts 36 and 37. The 33.87 s
control passed the I/O tests and returned `null` for the common IRQ.

## Register checks

The driver needs 4 KiB pages and four doorbells, two for the admin
queue pair and two for I/O. It checks the advertised stride against
the size of BAR0 before using any of them. Controller disable and enable
each have a deadline taken from CAP.TO in 500 ms units, with a minimum
of one second. The driver rejects all-ones reads of CSTS and checks for
fatal status before accepting the ready bit during enable. It allows
reset to clear an existing fatal error. See the
[NVM Express Base Specification, CAP and CSTS](https://nvmexpress.org/wp-content/uploads/NVM-Express-Base-Specification-Revision-2.3-2025.08.01-Ratified.pdf#page=80).
Extended CRTO deadlines beyond 127.5 seconds are unsupported.

Run `scripts/test-bringup.sh` for simulated register sequences. Add
`--nvme-limits` to the [boot test](../README.md#boot-test-an-image-without-the-board)
to give the root disk the test M10's limits. QEMU advertises MQES 127
and MDTS 5. The guest must report a 64-entry submission queue, a
128-entry completion queue and 128 KiB commands.

Identify commands and queue creation must complete successfully before
the driver uses the reply. For a namespace, it checks the capacity,
selected format, transfer limit and byte count. The
[NVM Command Set specification, Identify Namespace](https://nvmexpress.org/wp-content/uploads/NVM-Express-NVM-Command-Set-Specification-Revision-1.2-2025.08.01-Ratified.pdf#page=83)
defines two high bits for format indices when more than 16 formats
are available. The driver handles all 64 indices. It skips formats
with metadata, since the current read and write paths only supply space
for the logical block data.

## NVMe write completion

The disk interface has no separate flush operation. The updated NVMe
driver sets Force Unit Access on writes from both buffered and ring
I/O. A successful command now requires that write to reach persistent
storage before completion. This can slow writes on drives with a
volatile cache. It does not flush dirty pages that the filesystem
has not sent to the driver. See the Write command in the
[NVM Command Set specification](https://nvmexpress.org/wp-content/uploads/NVM-Express-NVM-Command-Set-Specification-Revision-1.2-2025.08.01-Ratified.pdf).

## DMA completion ordering

The submission queue uses a barrier before the doorbell write. On the
return path, the controller publishes the phase bit in the last word
of a 16-byte completion entry. The driver checks that bit before reading
the other fields or the data buffer. On AArch64 it orders those loads
with `dmb oshld`, as in the
[Linux NVMe completion loop](https://github.com/torvalds/linux/blob/master/drivers/nvme/host/pci.c#L1734-L1742)
and [arm64 DMA barriers](https://github.com/torvalds/linux/blob/master/arch/arm64/include/asm/barrier.h).

To check a source build, inspect the target executable with

```sh
target=aarch64-unknown-redox
exe=redox/recipes/core/base/target/$target/build/$target/release/nvmed
llvm-objdump -d --no-show-raw-insn "$exe" | grep -B10 -A8 'dmb[[:space:]]*oshld'
```

Look for a halfword load at offset 14, the phase comparison and branch,
then the barrier before the remaining loads. A QEMU boot checks that
the queues still work. It cannot rule out a physical bus ordering issue.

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
test_nvme_probe metadata 1 off
test_nvme_probe timeout 2 off
```

The second command makes the failing controller start first. For
`error`, QEMU reports an I/O error on reads of sector zero. Before the
fix, the partition scan repeated the failing read and Redox published
the disk anyway. The runner checks for one failed command, a missing
disk scheme and an independent healthy root. With `mixed`, it also
checks that namespace 1 is absent and reads 4,096 bytes from namespace 2
on the same controller. The `metadata` case gives namespace 1 eight
additional bytes per block and namespace 2 plain 4 KiB sectors. The
first must be excluded before issuing any read. For `timeout`, the
backing device takes four seconds
per read. This also slows down UEFI. The shell must remain usable after
the late completion. See `serial.log` and `result.json` in each output
directory. These tests exercise the generic driver. The RK3399 link,
PHY, power supply and Optane hardware require the
[attended checks](board-checks.md#one-attended-session).
